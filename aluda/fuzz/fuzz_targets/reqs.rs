//! A requirements document (`aluda_reqs::loads`) on arbitrary text.
//!
//! Oracles: loading never panics, whatever the text; a document that loads
//! survives `dumps`, loads again to the same model and requirement set, and
//! dumps to the same text the second time; and validation of a loaded
//! document is deterministic.
#![no_main]
#![forbid(unsafe_code)]

use aluda_reqs::{dumps, loads, validate};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = core::str::from_utf8(data) else {
        return;
    };
    let Ok((model, requirements)) = loads(src) else {
        return;
    };
    let once = dumps(&model, &requirements);
    let Ok((again_model, again_requirements)) = loads(&once) else {
        panic!("a dumped document did not load again:\n{once}");
    };
    assert_eq!(again_model, model, "model changed through a round trip");
    assert_eq!(
        again_requirements, requirements,
        "requirements changed through a round trip"
    );
    assert_eq!(dumps(&again_model, &again_requirements), once);
    assert_eq!(
        validate(&model, &requirements),
        validate(&again_model, &again_requirements)
    );
});
