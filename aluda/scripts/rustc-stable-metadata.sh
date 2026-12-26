#!/usr/bin/env bash
# RUSTC_WRAPPER for aluda payload builds (aluda-codegen-wasm): replaces
# cargo's `-C metadata=<hash>` on wasm32 units with a hash of the rustc
# command line in which every checkout-dependent part is normalized, so
# the crate identities (StableCrateId), and with them the symbol hashes,
# do not depend on where the repositories or the generated crate live.
#
# Adapted from jvishnefske/middleware payloads/scripts/rustc-stable-metadata.sh
# (whose header documents why: cargo folds the absolute path of a path
# dependency outside the workspace root into its metadata hash,
# rust-lang/cargo#7645/#15122, and --remap-path-prefix cannot reach that
# hash). The adaptation: instead of a single MW_REPO root this script
# normalizes MULTIPLE roots, passed via ALUDA_META_ROOTS as colon-separated
# `name=path` pairs applied in order (so pass the most deeply nested path
# first, e.g. the generated-crate dir before the aluda checkout that may
# contain it). Each `path` is replaced by `/name` in the hashed key.
#
# Host units (build scripts, proc macros: no `--target`) and cargo's
# queries (`-vV`, `--print`) pass through untouched.
#
#   RUSTC_WRAPPER=scripts/rustc-stable-metadata.sh \
#     ALUDA_META_ROOTS='gen=<crate-dir>:mw=<middleware>:aluda=<aluda>:home=<home>' \
#     cargo build --target wasm32-unknown-unknown ...
set -euo pipefail
rustc="$1"
shift
roots="${ALUDA_META_ROOTS:?ALUDA_META_ROOTS: colon-separated name=path pairs}"
registry="${CARGO_HOME:-$HOME/.cargo}/registry"

wasm=0
for a in "$@"; do
  case "$a" in
    wasm32-*|--target=wasm32-*) wasm=1 ;;
    *) ;;
  esac
done
if [[ "$wasm" = 0 ]]; then
  exec "$rustc" "$@"
fi

args=()
key=()
skip_next=""
for a in "$@"; do
  if [[ -n "$skip_next" ]]; then
    case "$skip_next" in
      codegen)
        case "$a" in
          metadata=*) ;;                         # dropped: replaced below
          extra-filename=*) args+=(-C "$a") ;;   # file name only
          *) args+=(-C "$a"); key+=(-C "$a") ;;
        esac ;;
      extern) args+=(--extern "$a"); key+=(--extern "${a%%=*}") ;;
      path) args+=("$prev" "$a") ;;
      *) echo "rustc-stable-metadata.sh: unexpected skip_next state: $skip_next" >&2; exit 1 ;;
    esac
    skip_next=""
    continue
  fi
  case "$a" in
    -C) skip_next=codegen ;;
    -Cmetadata=*) ;;
    -Cextra-filename=*) args+=("$a") ;;
    --extern) skip_next=extern ;;
    -L|--out-dir) prev="$a"; skip_next=path ;;
    -L*|--out-dir=*|--remap-path-prefix=*|--diagnostic-width=*|--color=*) args+=("$a") ;;
    *) args+=("$a"); key+=("$a") ;;
  esac
done

# Normalization: the cargo registry, then each configured root in the
# order given (first match wins for nested paths).
sed_args=(-e "s|$registry|/cargo/registry|g")
IFS=':' read -ra pairs <<< "$roots"
for pair in "${pairs[@]}"; do
  name="${pair%%=*}"
  path="${pair#*=}"
  sed_args+=(-e "s|$path|/$name|g")
done

normalized="$(printf '%s\n' "${key[@]}" "version=${CARGO_PKG_VERSION:-}" \
  | sed "${sed_args[@]}")"
hash="$(printf '%s' "$normalized" | sha256sum | cut -c1-16)"
exec "$rustc" "${args[@]}" -C "metadata=$hash"
