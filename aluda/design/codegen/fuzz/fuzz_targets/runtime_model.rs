//! Model text through the same stages as `expand_model_text`: schema
//! validation, parsing, code generation.
//!
//! Oracles: no stage panics, and whatever the generator returns for a model
//! that passed the schema and the parser is syntactically valid Rust (it is
//! spliced into the user's crate by the macro).
#![no_main]
#![forbid(unsafe_code)]

use aluda_runtime_codegen_fuzz::{generator, parser, validator};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if validator::validate_yaml(text).is_err() {
        return;
    }
    let Ok(model) = parser::parse_model(text) else {
        return;
    };
    if let Ok(tokens) = generator::generate_code(&model) {
        if let Err(e) = syn::parse2::<syn::File>(tokens.clone()) {
            panic!("generated code does not parse: {e}\n{tokens}");
        }
    }
});
