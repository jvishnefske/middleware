# aluda/design: aluda-runtime and its model code generator

This workspace was the `jvishnefske/middleware-design` repository, brought
in with its history. It holds:

- `runtime/` (`aluda-runtime`): a `no_std`, heap-free framework for control
  software: unit-typed quantities, bounded collections, components with
  typed ports, control blocks (PID, filters, limiters, state space), state
  machines and telemetry framing.
- `codegen/` (`aluda-runtime-codegen`): the `middleware_model!` proc macro,
  which turns a YAML model (`schema/model.schema.json`) into components and
  state machines on `aluda-runtime`. Its parser is fuzzed
  (`codegen/fuzz`, target `runtime_model`).
- `checks/nostd-gen`: builds generated code for `thumbv6m-none-eabi`.
- `xtask`: `cargo xtask trace --check` keeps `design.md`'s requirements
  and `docs/traceability.md` in step with the tests that verify them.

It is its own cargo workspace, with the ISO 26262-6 lint set in its
`Cargo.toml` and a pinned toolchain (the compile-fail tests compare
rustc's diagnostics). CI is the `Runtime (aluda/design)` job in
`.github/workflows/aluda.yml`.

```sh
cd aluda/design
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask trace --check
```
