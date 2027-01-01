//! The model loader (`aluda_model::parse` / `parse_with_diags`) on arbitrary
//! text: TOML syntax, the schema checks, the state-machine guard and action
//! grammars, sweeps and scenarios; then, for a model that parses, the
//! lowering to the IR (`aluda_ir::lower`), the resolution of its equations
//! (`aluda_ir::system::build`) and a few milliseconds of each scenario.
//!
//! Oracles: the model is absent exactly when an error diagnostic is present
//! (as documented), `parse` agrees with `parse_with_diags`, every
//! diagnostic span lies inside the source on character boundaries, a model
//! with equations has a system exactly when nothing in them is an error,
//! and parsing, lowering and simulating are deterministic.
#![no_main]
#![forbid(unsafe_code)]

use aluda_model::{Diag, Model, Severity, parse, parse_with_diags};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = core::str::from_utf8(data) else {
        return;
    };
    let (model, diags) = parse_with_diags(src);
    let has_error = diags.iter().any(|d| d.severity == Severity::Error);
    assert_eq!(
        model.is_none(),
        has_error,
        "model presence disagrees with the diagnostics: {diags:?}"
    );
    check_spans(src, &diags);

    match parse(src) {
        Ok(m) => {
            assert_eq!(
                Some(&m),
                model.as_ref(),
                "parse and parse_with_diags differ"
            );
            let first = aluda_ir::lower(&m);
            let second = aluda_ir::lower(&m);
            assert_eq!(
                first.is_ok(),
                second.is_ok(),
                "lowering is not deterministic"
            );
            if let Err(d) = &first {
                assert!(!d.is_empty(), "lowering failed without a diagnostic");
                check_spans(src, d);
            }
            check_system(src, &m);
        }
        Err(all) => {
            assert!(model.is_none());
            assert_eq!(all, diags, "parse returned other diagnostics");
        }
    }
});

fn check_system(src: &str, model: &Model) {
    let (system, diags) = aluda_ir::system::build(model);
    check_spans(src, &diags);
    let sound = !diags.iter().any(|d| d.severity == Severity::Error);
    assert_eq!(
        system.is_some(),
        sound && model.has_equations(),
        "a system disagrees with the diagnostics: {diags:?}"
    );
    let Some(system) = system else { return };
    for case in system.cases.iter().take(2) {
        let mut case = case.clone();
        case.t_end_s = case.t_end_s.min(0.005);
        let digest = |r: aluda_sim::system::SystemRun| r.recorder.digest();
        assert_eq!(
            digest(aluda_sim::system::run(&system, &case)),
            digest(aluda_sim::system::run(&system, &case)),
            "a run is not reproduced"
        );
    }
}

fn check_spans(src: &str, diags: &[Diag]) {
    for d in diags {
        assert!(!d.code.is_empty(), "diagnostic without a code: {d:?}");
        if let Some(span) = &d.span {
            assert!(
                span.start <= span.end && span.end <= src.len(),
                "span outside the source: {d:?}"
            );
            assert!(
                src.is_char_boundary(span.start) && src.is_char_boundary(span.end),
                "span splits a character: {d:?}"
            );
        }
    }
}
