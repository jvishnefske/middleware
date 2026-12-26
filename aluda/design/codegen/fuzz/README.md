# Fuzzing aluda-runtime-codegen

`aluda-runtime-codegen` turns model YAML into Rust at compile time, so its
parsing and generation run on text the user writes. This crate fuzzes that
pipeline with cargo-fuzz (libFuzzer).

The codegen crate is a proc-macro crate, which other crates cannot call, so
`src/lib.rs` compiles its `model`, `parser`, `validator` and `generator`
modules straight from `../src`.

## Targets

- `runtime_model`: model text through the macro's stages (schema check, parse,
  generate). Oracles: no stage panics, and code generated for a model that
  passed the schema and the parser parses as a Rust file.

Seeds in `corpus/runtime_model` are the repository's example model and the test
fixtures, plus regressions.

## Running

```sh
cd aluda/design/codegen
cargo +nightly fuzz run runtime_model -- -max_total_time=60
```

CI (the repository's `.github/workflows/fuzz.yml`) runs each target for 60 s on pull requests
and pushes, and for 600 s daily, keeping the grown corpus in the Actions cache.
