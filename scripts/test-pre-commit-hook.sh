#!/usr/bin/env bash
# Tests `.githooks/pre-commit` and the `just hooks` installation recipe.
# Runs both fast stubbed-cargo dispatch tests and a real cargo fmt + clippy
# end-to-end test on a minimal temporary crate.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HOOK="$REPO_ROOT/.githooks/pre-commit"

[[ -x "$HOOK" ]] || { echo "FAIL: $HOOK is missing or not executable" >&2; exit 1; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

init_repo() {
    local dir="$1"
    mkdir -p "$dir"
    git -C "$dir" init -q
    git -C "$dir" config user.email "test@example.com"
    git -C "$dir" config user.name "Test"
}

# Create a stub cargo that logs invocations and optionally fails a subcommand.
make_stub_cargo() {
    local bin="$1" log="$2" fail_sub="${3:-}"
    cat >"$bin" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "$log"
if [[ -n "$fail_sub" && "\${1:-}" == "$fail_sub" ]]; then
    exit 1
fi
exit 0
EOF
    chmod +x "$bin"
}

assert_log_eq() {
    local label="$1" log="$2" expected="$3"
    local actual=""
    [[ -f "$log" ]] && actual="$(cat "$log")"
    if [[ "$actual" != "$expected" ]]; then
        echo "FAIL ($label): unexpected cargo invocations" >&2
        echo "--- expected ---" >&2
        printf '%s\n' "$expected" >&2
        echo "--- actual ---" >&2
        printf '%s\n' "$actual" >&2
        exit 1
    fi
}

# --- 1. Stubbed dispatch tests ----------------------------------------------

stub_repo="$tmp/stub-repo"
init_repo "$stub_repo"

mkdir -p "$stub_repo/gateway/src" \
    "$stub_repo/board-pins/src" \
    "$stub_repo/firmware/src" \
    "$stub_repo/payloads/sdk/src" \
    "$stub_repo/scripts/verify-stack/src"

cat >"$stub_repo/Cargo.toml" <<'EOF'
[package]
name = "middleware"
version = "0.1.0"
edition = "2024"

[workspace]
members = ["gateway", "board-pins"]
exclude = ["firmware", "payloads"]
EOF

cat >"$stub_repo/gateway/Cargo.toml" <<'EOF'
[package]
name = "mw-gateway"
version = "0.1.0"
edition = "2024"
EOF

cat >"$stub_repo/board-pins/Cargo.toml" <<'EOF'
[package]
name = "board-pins"
version = "0.1.0"
edition = "2024"
EOF

cat >"$stub_repo/firmware/Cargo.toml" <<'EOF'
[package]
name = "esp-base"
version = "0.1.0"
edition = "2024"

[workspace]
EOF

cat >"$stub_repo/payloads/Cargo.toml" <<'EOF'
[workspace]
members = ["sdk"]
EOF

cat >"$stub_repo/payloads/sdk/Cargo.toml" <<'EOF'
[package]
name = "payload-sdk"
version = "0.1.0"
edition = "2024"
EOF

cat >"$stub_repo/scripts/verify-stack/Cargo.toml" <<'EOF'
[package]
name = "verify-stack"
version = "0.1.0"
edition = "2024"

[workspace]
EOF

# 1a. Non-Rust staged files: hook exits 0 without calling cargo.
log="$tmp/case-1a.log"
make_stub_cargo "$tmp/cargo-ok" "$log"
printf 'hello\n' >"$stub_repo/README.md"
git -C "$stub_repo" add README.md
(cd "$stub_repo" && CARGO="$tmp/cargo-ok" "$HOOK")
assert_log_eq "non-rust files" "$log" ""
git -C "$stub_repo" reset -q

# 1b. Single root-workspace crate staged.
log="$tmp/case-1b.log"
make_stub_cargo "$tmp/cargo-ok" "$log"
printf 'pub fn a() {}\n' >"$stub_repo/gateway/src/lib.rs"
git -C "$stub_repo" add gateway/src/lib.rs
(cd "$stub_repo" && CARGO="$tmp/cargo-ok" "$HOOK")
assert_log_eq "single root crate" "$log" \
    "$(printf '%s\n%s' \
        'fmt --check -p mw-gateway' \
        'clippy -p mw-gateway --all-targets --all-features -- -D warnings')"
git -C "$stub_repo" reset -q

# 1c. Multiple root-workspace crates staged: batched in sorted order.
log="$tmp/case-1c.log"
make_stub_cargo "$tmp/cargo-ok" "$log"
printf 'pub fn b() {}\n' >"$stub_repo/board-pins/src/lib.rs"
git -C "$stub_repo" add gateway/src/lib.rs board-pins/src/lib.rs
(cd "$stub_repo" && CARGO="$tmp/cargo-ok" "$HOOK")
assert_log_eq "multiple root crates" "$log" \
    "$(printf '%s\n%s' \
        'fmt --check -p board-pins -p mw-gateway' \
        'clippy -p board-pins -p mw-gateway --all-targets --all-features -- -D warnings')"
git -C "$stub_repo" reset -q

# 1d. Standalone cross-target workspaces (firmware + nested payloads/sdk): fmt only.
log="$tmp/case-1d.log"
make_stub_cargo "$tmp/cargo-ok" "$log"
printf 'pub fn f() {}\n' >"$stub_repo/firmware/src/lib.rs"
printf 'pub fn s() {}\n' >"$stub_repo/payloads/sdk/src/lib.rs"
git -C "$stub_repo" add firmware/src/lib.rs payloads/sdk/src/lib.rs
(cd "$stub_repo" && CARGO="$tmp/cargo-ok" "$HOOK" 2>/dev/null)
assert_log_eq "standalone cross workspaces" "$log" \
    "$(printf '%s\n%s' \
        'fmt --all --check --manifest-path firmware/Cargo.toml' \
        'fmt --all --check --manifest-path payloads/Cargo.toml')"
git -C "$stub_repo" reset -q

# 1e. Standalone host workspace (scripts/verify-stack): fmt + host clippy.
log="$tmp/case-1e.log"
make_stub_cargo "$tmp/cargo-ok" "$log"
printf 'pub fn v() {}\n' >"$stub_repo/scripts/verify-stack/src/lib.rs"
git -C "$stub_repo" add scripts/verify-stack/src/lib.rs
(cd "$stub_repo" && CARGO="$tmp/cargo-ok" "$HOOK")
assert_log_eq "standalone host workspace" "$log" \
    "$(printf '%s\n%s' \
        'fmt --all --check --manifest-path scripts/verify-stack/Cargo.toml' \
        'clippy --manifest-path scripts/verify-stack/Cargo.toml --all-targets -- -D warnings')"
git -C "$stub_repo" reset -q

# 1f. Failing fmt aborts before clippy.
log="$tmp/case-1f.log"
make_stub_cargo "$tmp/cargo-fail-fmt" "$log" fmt
git -C "$stub_repo" add gateway/src/lib.rs
if (cd "$stub_repo" && CARGO="$tmp/cargo-fail-fmt" "$HOOK"); then
    echo "FAIL (fmt failure): hook exited 0 when fmt failed" >&2
    exit 1
fi
assert_log_eq "fmt failure short-circuits" "$log" "fmt --check -p mw-gateway"

# 1g. Failing clippy fails the hook.
log="$tmp/case-1g.log"
make_stub_cargo "$tmp/cargo-fail-clippy" "$log" clippy
if (cd "$stub_repo" && CARGO="$tmp/cargo-fail-clippy" "$HOOK"); then
    echo "FAIL (clippy failure): hook exited 0 when clippy failed" >&2
    exit 1
fi
assert_log_eq "clippy failure" "$log" \
    "$(printf '%s\n%s' \
        'fmt --check -p mw-gateway' \
        'clippy -p mw-gateway --all-targets --all-features -- -D warnings')"
git -C "$stub_repo" reset -q

# --- 2. Real cargo fmt + clippy end-to-end test -----------------------------

real_repo="$tmp/real-repo"
init_repo "$real_repo"
mkdir -p "$real_repo/src"
cat >"$real_repo/Cargo.toml" <<'EOF'
[package]
name = "hook-e2e"
version = "0.1.0"
edition = "2024"
EOF

# 2a. Badly formatted Rust file must fail.
printf 'pub fn add(a:i32,b:i32)->i32{a+b}\n' >"$real_repo/src/lib.rs"
git -C "$real_repo" add Cargo.toml src/lib.rs
if (cd "$real_repo" && "$HOOK" >/dev/null 2>&1); then
    echo "FAIL (real fmt): unformatted code passed the hook" >&2
    exit 1
fi

# 2b. Formatted code with a clippy warning must fail (-D warnings).
cat >"$real_repo/src/lib.rs" <<'EOF'
pub fn always_true(x: i32) -> bool {
    x == x
}
EOF
git -C "$real_repo" add src/lib.rs
if (cd "$real_repo" && "$HOOK" >/dev/null 2>&1); then
    echo "FAIL (real clippy): clippy warning passed the hook" >&2
    exit 1
fi

# 2c. Clean formatted code must pass, including when invoked via core.hooksPath.
cat >"$real_repo/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
EOF
mkdir -p "$real_repo/.githooks"
cp "$HOOK" "$real_repo/.githooks/pre-commit"
git -C "$real_repo" config core.hooksPath .githooks
git -C "$real_repo" add src/lib.rs
git -C "$real_repo" commit -q -m "clean commit"

# --- 3. Verify justfile defines the single `hooks` installer recipe ---------

grep -Eq '^hooks:$' "$REPO_ROOT/justfile" || {
    echo "FAIL: justfile is missing the 'hooks:' recipe" >&2
    exit 1
}
grep -Eq 'git config core\.hooksPath \.githooks' "$REPO_ROOT/justfile" || {
    echo "FAIL: justfile hooks recipe does not set core.hooksPath to .githooks" >&2
    exit 1
}

echo "OK: pre-commit hook tests passed"
