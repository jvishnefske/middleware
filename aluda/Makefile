# Aluda Model-Based Development - Makefile
# Rust workspace targets (see design-rust.md); cargo runs inside the nix dev shell.

.PHONY: all test test-pil coverage coverage-pil fmt fmt-check lint wasm image nix-check fuzz clean help

# The fifteen workspace members, named one by one. `cargo fmt --all` follows
# the path dependencies into the middleware crates at the repository root,
# which ci.yml formats on their own, so formatting here is scoped with -p.
MEMBERS := -p aluda-model -p aluda-ir -p aluda-robot-core -p aluda-sim \
           -p aluda-lower -p aluda-payload-image -p aluda-codegen-wasm \
           -p aluda-rung -p aluda-sil -p aluda-hil -p aluda-app -p aluda-cli \
           -p aluda-reqs -p aluda-math -p aluda-verify

# Rung C4 is its own cargo workspace, and must be: `wasm-host` picks its
# interpreter at build time and wasmi wins when both backends are on, so
# an aluda-pil resolved beside aluda-sil would run rung C3 twice and
# report it as C4 (docs/fleet-rung.md §12.5). Every gate therefore runs
# twice: once here, once in there.
PIL := crates/aluda-pil

# Rung C4 reads the reference images rather than building them (it must
# not resolve the crate that drives cargo), so they are built first. This
# is the same `aluda build` an operator runs.
PIL_IMAGES := target/aluda-payloads

# Line-coverage floor, kept in step with the CI Coverage job. A ratchet:
# raise it as coverage improves, never lower it to get green.
#
# 85 since M9 (measured 85.14%, up from 82.43%). Note the C6 mesh tests
# need a container runtime: without one they skip and the figure falls by
# several points, so `make coverage` on a machine with no docker fails the
# floor. That is the honest reading -- the uncovered lines really are
# uncovered there -- and CI's runners always have a daemon.
COVERAGE_FLOOR := 85

# Rung C4's workspace is not in `cargo llvm-cov --workspace`, and code
# outside a coverage measurement is code outside the gate, so it has a
# floor of its own. 72 at M10 (measured 74.65%). Lower than the main
# floor for one visible reason: `aluda-pil/src/main.rs` is the printing
# and is 0%, while the decisions it prints are `cli.rs` at 97.67% --
# which is why they were moved there. The shared session is 88.50% here,
# because its test module is compiled by both rung crates.
PIL_COVERAGE_FLOOR := 72

# Everything CI gates, in the order it can safely run (one target dir).
all: fmt-check lint test

# Run the full Rust test suite (includes the traceability guard), then
# rung C4 in its own workspace.
test: test-pil
	nix develop -c cargo test --workspace

# Rung C4 (PIL). Separate workspace, so a separate invocation; the
# reference images come first, because this crate reads them.
.PHONY: test-pil
test-pil:
	nix develop -c cargo run --quiet -p aluda-cli --bin aluda -- build -o $(PIL_IMAGES)
	cd $(PIL) && ALUDA_SIL_WASM=$(CURDIR)/$(PIL_IMAGES) \
		nix develop $(CURDIR) -c cargo test

# Line coverage, gated on the same floor as CI. The middleware crates at the
# repository root are path dependencies with their own coverage gate
# (ci.yml), so COV_IGNORE leaves every top-level directory but aluda/ out
# of this number.
# CARGO_PROFILE_DEV_DEBUG=line-tables-only, as CI sets: coverage maps
# counters to lines, so full DWARF is dead weight. Measured: 12 GB of
# instrumented artifacts become 4.8 GB, with the same 82.4% line figure.
COV_IGNORE := ^$(abspath $(CURDIR)/..)/($(shell git -C .. ls-tree -d --name-only HEAD | grep -vx aluda | paste -sd'|' -))/

coverage: coverage-pil
	CARGO_PROFILE_DEV_DEBUG=line-tables-only nix develop -c cargo llvm-cov --workspace --no-report
	nix develop -c cargo llvm-cov report --summary-only \
		--ignore-filename-regex '$(COV_IGNORE)' --fail-under-lines $(COVERAGE_FLOOR)

# Rung C4's own coverage gate, in its own workspace.
.PHONY: coverage-pil
coverage-pil:
	nix develop -c cargo run --quiet -p aluda-cli --bin aluda -- build -o $(PIL_IMAGES)
	cd $(PIL) && ALUDA_SIL_WASM=$(CURDIR)/$(PIL_IMAGES) \
		CARGO_PROFILE_DEV_DEBUG=line-tables-only \
		nix develop $(CURDIR) -c cargo llvm-cov --no-report
	cd $(PIL) && nix develop $(CURDIR) -c cargo llvm-cov report --summary-only \
		--ignore-filename-regex '$(COV_IGNORE)' --fail-under-lines $(PIL_COVERAGE_FLOOR)

# Format the members in place, and rung C4's workspace.
fmt:
	nix develop -c cargo fmt $(MEMBERS)
	cd $(PIL) && nix develop $(CURDIR) -c cargo fmt

# The CI Format gate.
fmt-check:
	nix develop -c cargo fmt --check $(MEMBERS)
	cd $(PIL) && nix develop $(CURDIR) -c cargo fmt --check

# Clippy with warnings denied, both workspaces.
lint:
	nix develop -c cargo clippy --workspace --all-targets -- -D warnings
	cd $(PIL) && nix develop $(CURDIR) -c cargo clippy --all-targets -- -D warnings

# Build the wasm32 targets: sim kernel and the egui app.
wasm:
	nix develop -c cargo build --target wasm32-unknown-unknown -p aluda-sim -p aluda-app

# The web app as a container image (nix/image.nix): a docker-archive
# tarball at ./result, named localhost/aluda/aluda-app:<short rev>.
image:
	nix build .#image-aluda-app

# The CI "Web image (nix)" gate: the image's entry point against the real
# build, the CSP hashes, and nixfmt/ruff/shellcheck over nix/.
nix-check:
	nix build --no-link --print-build-logs \
		.#checks.x86_64-linux.serve \
		.#checks.x86_64-linux.csp-hashes \
		.#checks.x86_64-linux.lint

# Each fuzz target for FUZZ_SECONDS (fuzz/README.md). cargo-fuzz needs a
# nightly toolchain, which the nix dev shell does not carry: this uses
# rustup's (`rustup toolchain install nightly`, `cargo install cargo-fuzz`).
FUZZ_SECONDS ?= 60
fuzz:
	cd fuzz && for t in $$(cargo +nightly fuzz list); do \
		dict=""; [ -f "$$t.dict" ] && dict="-dict=$$t.dict"; \
		cargo +nightly fuzz run "$$t" -- -max_total_time=$(FUZZ_SECONDS) $$dict || exit 1; \
	done

# Clean build artifacts
clean:
	nix develop -c cargo clean
	cd $(PIL) && nix develop $(CURDIR) -c cargo clean
	rm -rf crates/aluda-app/dist

# Help target
help:
	@echo "Aluda Model-Based Development - Available targets:"
	@echo ""
	@echo "  make test      - Run cargo test across the workspace, and rung C4"
	@echo "  make test-pil  - Rung C4 (PIL) only, in its own workspace"
	@echo "  make coverage  - Line coverage, gated on the floors CI uses"
	@echo "  make coverage-pil - Rung C4's own coverage floor"
	@echo "  make fmt       - Format the workspace members"
	@echo "  make fmt-check - The CI Format gate"
	@echo "  make lint      - Run cargo clippy with warnings denied"
	@echo "  make wasm      - Build wasm32 targets (aluda-sim, aluda-app)"
	@echo "  make image     - Build the web app's container image (nix)"
	@echo "  make nix-check - The CI gate for the image and nix/"
	@echo "  make fuzz      - Run each fuzz target FUZZ_SECONDS (nightly)"
	@echo "  make clean     - Remove build artifacts"
	@echo "  make all       - Run fmt-check, lint and test (default)"
	@echo "  make help      - Show this help message"
