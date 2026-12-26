# Fuzzing

Coverage-guided fuzz targets ([cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz),
libFuzzer) for the text an operator or a repository hands the tools: model
files and physical target models. The crate in this directory is its own
workspace and, like the root one, needs `jvishnefske/middleware` checked out
beside this repository (`../middleware`).

| Target | Entry points | Oracles beyond "no panic" |
|---|---|---|
| `model` | `aluda_model::parse` / `parse_with_diags` (TOML, schema, state-machine guard and action grammars, sweeps, scenarios), then `aluda_ir::lower` | the model is absent exactly when an error diagnostic is; the two entry points agree; every span is inside the source on character boundaries; lowering is deterministic and never fails silently |
| `physical` | `aluda_rung::physical::parse_physical`, then `judge_target` with measured facts from the input | the model is absent exactly when an error diagnostic is; spans in bounds; a verdict passes exactly when no row failed |

Seeds (`corpus/<target>/seed-*`) are the shipped models (`models/`,
`golden/`) and target models (`models/targets/`); `model.dict` holds the
models' keys and the guard/action grammar's tokens. Inputs libFuzzer adds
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

`.github/workflows/fuzz.yml` runs every target for 60 s on pull requests and
pushes to `main`, for 10 minutes each in a daily scheduled run, and for a
chosen time from `workflow_dispatch`. The corpus is kept in the Actions
cache between runs, and crash inputs are uploaded as an artifact.
