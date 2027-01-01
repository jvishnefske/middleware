//! What goes to an SMT solver and what comes back (`aluda_verify`): the
//! formula written for an arbitrary contract clause, and an arbitrary
//! reply read as if the solver had said it.
//!
//! Oracles: a formula is balanced, holds only the characters the writer
//! uses (so no text of a model can reach the solver) and asks for at most
//! one value per leaf; a reply gives exactly the values asked for, each an
//! ordinary number; and when the formula is not written because the bounds
//! rule every point out, no tried point answers the question.
#![no_main]
#![forbid(unsafe_code)]

use aluda_math::block::{ParamDecl, PortDecl, Source, Timing, build};
use aluda_math::functions::Functions;
use aluda_math::interval::{Range, Region};
use aluda_verify::question::{Question, Space};
use aluda_verify::reply::{Reply, read};
use aluda_verify::sample::{Draw, notable, point};
use aluda_verify::smt::{Arithmetic, script};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = core::str::from_utf8(data) else {
        return;
    };
    let (clause, reply) = text.split_once('%').unwrap_or((text, text));
    answer(reply);
    formula(clause);
});

fn answer(text: &str) {
    for count in [0, 3] {
        if let Reply::Sat(values) = read(text, count) {
            assert_eq!(values.len(), count);
            assert!(values.iter().flatten().all(|v| v.is_finite()));
        }
    }
}

fn formula(clause: &str) {
    let port = |name: &str, boolean: bool| PortDecl {
        name: name.to_owned(),
        boolean,
        ..PortDecl::default()
    };
    let built = build(&Source {
        inputs: &[port("a", false), port("b", false), port("c", true)],
        outputs: &[],
        params: &[ParamDecl {
            name: "k".to_owned(),
            value: 1.5,
            ..ParamDecl::default()
        }],
        timing: Timing::Continuous,
        equations: "",
        requires: &[],
        ensures: &[clause.to_owned()],
        invariants: &[],
        functions: &Functions::default(),
    });
    let Ok((block, _)) = built else { return };
    let space = Space {
        region: Region {
            inputs: vec![Range::new(-4.0, 4.0), Range::FINITE, Range::new(0.0, 1.0)],
            states: Vec::new(),
            params: vec![Range::new(0.5, 2.0)],
        },
        booleans: vec![false, false, true, false],
    };
    let facts = [block.ensures[0].id];
    let question = Question {
        dag: &block.dag,
        space: &space,
        facts: &facts,
    };
    match script(&question, Arithmetic::Running) {
        Some(running) => {
            shape(&running.text);
            assert!(running.asked.len() <= space.len());
            if let Some(exact) = script(&question, Arithmetic::Exact) {
                shape(&exact.text);
            }
        }
        None => {
            let replay = question.replay();
            let notable = notable(block.dag.nodes());
            let mut draw = Draw::new(9);
            for _ in 0..50 {
                let p = point(&space, &mut draw, &notable);
                assert!(
                    !replay.holds(&p),
                    "{p:?} answers a question without answers"
                );
            }
        }
    }
}

fn shape(text: &str) {
    let mut depth = 0i64;
    for c in text.chars() {
        depth += i64::from(c == '(') - i64::from(c == ')');
        assert!(depth >= 0, "unbalanced");
        assert!(
            c.is_ascii_alphanumeric() || "() .:_-+*/<>=\n".contains(c),
            "{c:?} in a formula"
        );
    }
    assert_eq!(depth, 0, "unbalanced");
}
