# Fuzzing

Coverage-guided fuzz targets ([cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz),
libFuzzer) for the text an operator or a repository hands the tools: model
files, physical target models and requirements documents. The crate in this
directory is its own workspace and, like aluda's, builds against the
middleware crates at the repository root.

| Target | Entry points | Oracles beyond "no panic" |
|---|---|---|
| `model` | `aluda_model::parse` / `parse_with_diags` (TOML, schema, state-machine guard and action grammars, sweeps, scenarios), then `aluda_ir::lower`, `aluda_ir::system::build` and a few milliseconds of each scenario | the model is absent exactly when an error diagnostic is; the two entry points agree; every span is inside the source on character boundaries; lowering and simulating are deterministic and nothing fails silently |
| `equations` | `aluda_math` (equations, a function and a contract clause), then the lowered step and its interval bounds | problems lie inside their text on character boundaries; building is deterministic; a step gives ordinary numbers for any inputs, NaN and infinities included; every value is inside its bounds |
| `solver` | `aluda_verify`: the formula for a contract clause (`smt::script`), and a solver's reply (`reply::read`) | a formula is balanced and holds only the writer's own characters, never text of the model; a question ruled out by bounds has no answer among tried points; a reply gives exactly the values asked for, all ordinary numbers |
| `edit` | `aluda_edit`: a list of edits applied to a model file | a refused edit changes nothing; what an edit leaves is TOML and reads back as what the editor holds |
| `reqs` | `aluda_reqs::loads` (requirements documents: JSON shape, then the model's and the requirement set's refusals), `dumps`, `validate` | a loaded document round-trips to the same model and requirement set and dumps to the same text twice; validation is deterministic |
| `physical` | `aluda_rung::physical::parse_physical`, then `judge_target` with measured facts from the input | the model is absent exactly when an error diagnostic is; spans in bounds; a verdict passes exactly when no row failed |

Seeds (`corpus/<target>/seed-*`) are the shipped models (`models/`,
`golden/`), target models (`models/targets/`) and the worked
requirements example (`crates/aluda-reqs/tests/fixtures`); `model.dict` holds the
models' keys and the guard/action grammar's tokens, `equations.dict` the
words of the equation language and `solver.dict` also a solver's, and
`edit.dict` the edits. Inputs libFuzzer adds
locally are ignored by git.

Not fuzzed: `aluda-app`'s `live::decode` (a fixed-length `f64` split) and
`aluda-hil`'s `ctl::parse_*` (line-prefix scans of `mwctl`'s own output;
the crate pulls in middleware's Zenoh stack).

## Running locally

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
make fuzz FUZZ_SECONDS=60            # every target
cd fuzz && cargo +nightly fuzz run model -- -max_total_time=60 -dict=model.dict
```

A crash is written to `fuzz/artifacts/<target>/`; replay it with
`cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<file>` and add the
minimized input as a test next to the fix.

## CI

The repository's `.github/workflows/fuzz.yml` runs every target for 60 s on pull requests and
pushes to `main`, for 10 minutes each in a daily scheduled run, and for a
chosen time from `workflow_dispatch`. The corpus is kept in the Actions
cache between runs, and crash inputs are uploaded as an artifact.
