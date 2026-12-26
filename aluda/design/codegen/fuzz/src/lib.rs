//! The model pipeline of `aluda-runtime-codegen`, compiled from its sources for
//! fuzzing (a proc-macro crate exports only its macros).
#![forbid(unsafe_code)]

#[path = "../../src/model.rs"]
pub mod model;
#[path = "../../src/parser.rs"]
pub mod parser;
#[path = "../../src/validator.rs"]
pub mod validator;

/// Holds `generator.rs` in its real directory, so that its `mod component;`
/// (and siblings) resolve to `src/generator/*.rs` as in the crate itself.
#[path = "../../src"]
pub mod src_dir {
    pub mod generator;
}
pub use src_dir::generator;
