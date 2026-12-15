# Trait style

One style for every first-party public trait in this workspace. The `no_std`,
no-heap core in `src/` is the reference: a trait written this way runs on a
Cortex-M board, in a test, and on a tokio host with the same code. Vendored
code (`firmware-imxrt/vendor/`) and test fixtures are not covered.

`tests/trait_style.rs` enforces the rules marked **[checked]**. Existing
violations are listed in `tests/trait_style_baseline.txt`; the test fails on a
new violation and on a baseline entry that has been fixed, so the list only
shrinks. `MW_BLESS_TRAIT_STYLE=1 cargo test --test trait_style` rewrites it
after a deliberate change.

## Rules

1. **Async is `async fn` in the trait.** [checked] No `BoxFuture`,
   `Pin<Box<dyn Future>>` or `async_trait` in a trait: they need an allocator
   and a `Send` bound the caller never asked for. A host-only trait whose
   futures must be `Send` writes `fn f(&mut self) -> impl Future<Output = ..> + Send`
   instead (the `wsgw` `Socket` does).
2. **A fallible trait names its error.** [checked] An implementor-specific
   failure is `type Error: core::fmt::Debug;` and `-> Result<_, Self::Error>`;
   a failure that is part of the trait's contract is a concrete typed enum
   (`HandlerError`). `String`, `&str`, `()` and `Box<dyn Error>` are violations:
   they lose the cause and cannot be matched on.
3. **Buffers belong to the caller.** Methods take `&mut [u8]` and return the
   filled prefix or its length. No `Vec`, `String` or `Box` in a `no_std`
   trait's signature.
4. **`&mut self` for anything with state or I/O; `&self` only for pure
   lookups** (`Codec`, hashing) and shared read-only views of time (`Clock`
   methods take `&self` so a clock can be shared by reference across tasks;
   virtual/test clocks that mutate use interior mutability).
5. **One definition per concept.** [checked] A trait name may be defined once
   in first-party code. Two `Clock`s with different units and receivers are a
   bug waiting for the wrong import. A real difference gets a different name
   (`MonotonicUs`), or the crate re-exports the canonical trait.
6. **Every public trait and method is documented.** [checked for the trait]
   Fallible methods have a `# Errors` section; async methods state whether they
   are cancel safe.
7. **Object safety is not assumed.** Generic methods and `async fn` make a trait
   non-object-safe on purpose. Where a host needs `dyn`, write a separate
   `dyn`-safe facade; do not bend the core trait.

## Adding or changing a trait

Write it to the rules, run `cargo test --test trait_style`, and fix what it
reports. A rule you cannot meet gets an entry in the baseline with the
reviewer's agreement, not a silent exception.

## Migration

Waves, each its own PR, each shrinking the baseline:

1. This PR: the style, the gate, the inventory.
2. `src/` core: the `Clock` family, `Datagram`, `Delay`.
3. `posix-node`, `service`, `wsgw`: host traits (rules 1, 2, 4).
4. `tools/*`: `mwctl`, `mw-key`, `graph-core`, `wire-core`.
5. `wasm-*` and `payloads`: the ABI-facing traits. The wasm ABI (v10) is frozen:
   a change there needs its own design note and a version bump.
6. Firmware crates, last, because each needs its own cross build.

Status: the baseline is empty. Wave 2 renamed mwctl's blocking seam
`BlockingDatagram` (the core's `Datagram` is the one `Datagram`; the `Clock`
family became one `Clock` before it). Wave 3 gave wsgw's `Socket`,
`Introspect` and node link (`NodeLink`, so `graph_core::Node` is the one
`Node`) associated error types, and named the blocking introspection seam
`BlockingIntrospect`. Wave 4 gave `mw fleet`'s `Runner` and `Http` typed
error enums (they are used as `dyn`) and documented `graph_core`'s `Node` and
`Plugin`. Wave 5 renamed the interpreter's import seam
`wasm_micro::ImportHost`; `wasm_hdl_ref::Host` is the ABI's host, and the
ABI (v10) did not change. The firmware crates had no violations; they build
against the renamed traits. Rules 3, 4 and 7 are not checked by the test and
are kept by review.
