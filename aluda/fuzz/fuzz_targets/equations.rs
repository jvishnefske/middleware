//! The equation language (`aluda_math`) on arbitrary text, as the
//! equations, a function and a contract clause of a block with fixed ports.
//!
//! Oracles: every problem lies inside the text it is about, on character
//! boundaries; a block is refused exactly when something is an error;
//! building is deterministic; and for a block that builds, whatever the
//! inputs are (infinities and NaN too), a sampled step gives ordinary
//! numbers and keeps its state ordinary, and every value it computes is
//! inside the bounds that interval analysis gives for a box around the
//! inputs.
#![no_main]
#![forbid(unsafe_code)]

use aluda_math::block::{Block, ParamDecl, Place, PortDecl, Source, Timing, build};
use aluda_math::functions::Functions;
use aluda_math::interval::{Bound, Range, Region, Tri, bounds};
use aluda_math::lower;
use libfuzzer_sys::fuzz_target;
use wire_core::real::Helpers;

fuzz_target!(|data: &[u8]| {
    // Three little-endian inputs at the end, the text before them.
    let (text, numbers) = data.split_at(data.len().saturating_sub(24));
    let Ok(text) = core::str::from_utf8(text) else {
        return;
    };
    let mut words: Vec<f64> = numbers
        .chunks_exact(8)
        .filter_map(|b| b.try_into().ok().map(f64::from_le_bytes))
        .collect();
    words.resize(3, 0.5);
    // `%` stands in no equation, so it separates the three texts.
    let mut parts = text.split('%');
    let equations = parts.next().unwrap_or_default();
    let definition = parts.next().unwrap_or("twice(x) = 2 * x");
    let clause = parts.next().unwrap_or("y <= 1");

    let (functions, problems) = Functions::new(&[definition]);
    for (_, p) in &problems {
        inside(definition, &p.span);
    }
    for timing in [Timing::Sampled { dt: 0.01 }, Timing::Continuous] {
        check(equations, clause, &functions, timing, &words);
    }
});

fn inside(text: &str, span: &core::ops::Range<usize>) {
    assert!(
        text.get(span.clone()).is_some(),
        "{span:?} is not in {text:?}"
    );
}

fn port(name: &str, boolean: bool) -> PortDecl {
    PortDecl {
        name: name.to_owned(),
        boolean,
        ..PortDecl::default()
    }
}

fn check(equations: &str, clause: &str, functions: &Functions, timing: Timing, words: &[f64]) {
    let source = Source {
        inputs: &[port("a", false), port("b", false), port("c", true)],
        outputs: &[port("y", false)],
        params: &[ParamDecl {
            name: "k".to_owned(),
            value: 1.5,
            unit: Some("m".to_owned()),
            range: None,
        }],
        timing,
        equations,
        requires: &[],
        ensures: &[clause.to_owned()],
        invariants: &[],
        functions,
    };
    let built = build(&source);
    assert_eq!(built, build(&source), "building is not deterministic");
    let problems = match &built {
        Ok((_, p)) | Err(p) => p,
    };
    for (place, p) in problems {
        inside(
            if *place == Place::Equations {
                equations
            } else {
                clause
            },
            &p.span,
        );
    }
    if let Ok((block, problems)) = built {
        assert!(problems.iter().all(|(_, p)| !p.error), "{problems:?}");
        run(&block, words);
    }
}

fn run(block: &Block, inputs: &[f64]) {
    let helpers = Helpers::new();
    let params: Vec<f64> = block.params.iter().map(|p| p.value).collect();
    let mut states = lower::starts(block, &params);
    assert!(
        states.iter().all(|s| s.is_finite()),
        "a start value is not a number"
    );
    if matches!(block.timing, Timing::Sampled { .. }) {
        let step = lower::step(block, &params);
        for _ in 0..3 {
            let mut words = inputs.to_vec();
            words.extend(&states);
            let all = step.eval(&|_| 0, &[], &words, &helpers);
            for &o in &step.outputs {
                assert!(all[o as usize].is_finite(), "an output is not a number");
            }
            states = step.stores.iter().map(|&(_, v)| all[v as usize]).collect();
            assert!(
                states.iter().all(|s| s.is_finite()),
                "a state is not a number"
            );
        }
    }
    if inputs.iter().any(|x| !x.is_finite()) {
        return;
    }
    contained(block, inputs, &states, &params, &helpers);
}

/// Every value of the step is inside its interval over a box around the
/// point.
fn contained(block: &Block, inputs: &[f64], states: &[f64], params: &[f64], helpers: &Helpers) {
    let around = |v: &[f64]| -> Vec<Range> {
        v.iter()
            .map(|&x| Range::new((x - 0.25).max(f64::MIN), (x + 0.25).min(f64::MAX)))
            .collect()
    };
    let region = Region {
        inputs: around(inputs),
        states: around(states),
        params: params.iter().map(|&x| Range::point(x)).collect(),
    };
    let roots: Vec<u32> = block
        .outputs
        .iter()
        .map(|o| o.raw)
        .chain(block.ensures.iter().map(|c| c.id))
        .collect();
    let need = block.dag.cone(&roots);
    let found = bounds(&block.dag, &need, &region);
    let program = lower::program(&block.dag, inputs.len(), params, &roots);
    let words: Vec<f64> = inputs.iter().chain(states).copied().collect();
    for (&root, value) in roots.iter().zip(lower::run(&program, &words, helpers)) {
        let fits = match found[root as usize] {
            Bound::Real(r) => r.contains(value),
            Bound::Cond(Tri::True) => value == 1.0,
            Bound::Cond(Tri::False) => value == 0.0,
            Bound::Cond(Tri::Unknown) => value == 0.0 || value == 1.0,
        };
        assert!(fits, "{value} is outside {:?}", found[root as usize]);
    }
}
