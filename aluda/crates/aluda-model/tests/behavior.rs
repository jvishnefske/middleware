//! Equations, contracts and ranges in the model file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_model::{Severity, parse_with_diags};

const MODEL: &str = r#"
schema_version = 1
name = "speed"
functions = ["twice(a) = a + a"]

[[components]]
name = "ctrl"
kind = "controller"
sample_ms = 10
params = [{ name = "kp", value = 0.5, range = [0.1, 2] }]
inputs = [{ name = "v", unit = "m/s", range = [-5, 5] }]
outputs = [{ name = "duty", range = [-1, 1], safe = 0 }, { name = "on", type = "bool", safe = true }]
equations = '''
# proportional
duty = clamp(kp * v, -1, 1)
on = v > 0
'''
requires = ["abs(v) <= 5"]
ensures = ["abs(duty) <= 1"]
invariants = []

[[scenarios]]
name = "step"
t_end_s = 1.0
inputs = { src.target = 2, src.enable = true }
expect = ["abs(ctrl.duty) < 1"]
"#;

fn codes(src: &str) -> Vec<(String, Severity)> {
    parse_with_diags(src)
        .1
        .into_iter()
        .map(|d| (d.code, d.severity))
        .collect()
}

#[test]
fn behavior_keys_parse_without_a_diagnostic() {
    let (model, diags) = parse_with_diags(MODEL);
    assert!(diags.is_empty(), "{diags:?}");
    let model = model.unwrap();
    assert!(model.has_equations());
    let c = &model.components[0];
    assert_eq!(c.sample_ms, Some(10));
    assert_eq!(c.params[0].range, Some((0.1, 2.0)));
    assert_eq!(c.inputs[0].range, Some((-5.0, 5.0)));
    assert_eq!(c.outputs[0].safe, Some(0.0));
    assert!(c.outputs[1].boolean && !c.outputs[0].boolean);
    assert_eq!(c.outputs[1].safe, Some(1.0));
    let s = &model.scenarios[0];
    let inputs: Vec<(&str, f64)> = s
        .inputs
        .iter()
        .map(|i| (i.path.as_str(), i.value))
        .collect();
    assert_eq!(inputs, [("src.target", 2.0), ("src.enable", 1.0)]);
}

#[test]
fn every_expression_knows_where_it_is_in_the_source() {
    let model = parse_with_diags(MODEL).0.unwrap();
    let c = &model.components[0];
    let eq = c.equations.as_ref().unwrap();
    let at = eq.text.find("clamp").unwrap();
    assert_eq!(&MODEL[eq.locate(&(at..at + 5)).unwrap()], "clamp");
    assert_eq!(&MODEL[c.requires[0].locate(&(0..3)).unwrap()], "abs");
    assert_eq!(&MODEL[model.functions[0].locate(&(0..5)).unwrap()], "twice");
    let expect = &model.scenarios[0].expect[0];
    assert_eq!(&MODEL[expect.locate(&(4..13)).unwrap()], "ctrl.duty");
}

/// A string with escapes is not in the source byte for byte, so a place
/// inside it is the whole string rather than a wrong place.
#[test]
fn an_escaped_string_is_located_as_a_whole() {
    let src = "schema_version = 1\nname = \"m\"\nfunctions = [\"f(x) =\\tx + y\"]\n";
    let model = parse_with_diags(src).0.unwrap();
    let f = &model.functions[0];
    assert_eq!(f.offset, None);
    assert_eq!(&src[f.locate(&(10..11)).unwrap()], "\"f(x) =\\tx + y\"");
}

#[test]
fn a_model_without_behavior_has_none() {
    let src = "schema_version = 1\nname = \"m\"\n[[components]]\nname = \"a\"\nkind = \"plant\"\n";
    let model = parse_with_diags(src).0.unwrap();
    assert!(!model.has_equations());
    assert_eq!(model.components[0].sample_ms, None);
}

#[test]
fn bad_behavior_is_a_spanned_error() {
    let with = |line: &str| {
        format!(
            "schema_version = 1\nname = \"m\"\n[[components]]\nname = \"a\"\nkind = \"b\"\n{line}\n"
        )
    };
    for (line, code) in [
        ("sample_ms = 0", "sample-time"),
        ("sample_ms = 2.5", "sample-time"),
        ("sample_ms = \"10\"", "sample-time"),
        ("equations = 3", "type-error"),
        ("requires = \"x\"", "type-error"),
        ("ensures = [1]", "type-error"),
        ("inputs = [{ name = \"x\", range = [1, 0] }]", "range"),
        ("inputs = [{ name = \"x\", range = [0, inf] }]", "range"),
        ("inputs = [{ name = \"x\", range = 3 }]", "type-error"),
        ("inputs = [{ name = \"x\", type = \"int\" }]", "type-error"),
        ("outputs = [{ name = \"x\", safe = nan }]", "type-error"),
        (
            "params = [{ name = \"k\", value = 3, range = [0, 1] }]",
            "range",
        ),
    ] {
        let src = with(line);
        let (model, diags) = parse_with_diags(&src);
        assert!(model.is_none(), "{line}");
        assert_eq!(diags.len(), 1, "{line}: {diags:?}");
        assert_eq!(diags[0].code, code, "{line}");
        let span = diags[0].span.clone().expect("a span");
        assert!(src[span].len() < 60);
    }
    let scenario = |inputs: &str| {
        format!(
            "schema_version = 1\nname = \"m\"\n[[scenarios]]\nname = \"s\"\nt_end_s = 1\ninputs = {inputs}\n"
        )
    };
    for inputs in ["3", "{ a = 1 }", "{ a.b = \"x\" }"] {
        assert_eq!(
            codes(&scenario(inputs)),
            [("scenario-input".to_owned(), Severity::Error)],
            "{inputs}"
        );
    }
}
