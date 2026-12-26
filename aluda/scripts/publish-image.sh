#!/usr/bin/env bash
# Publish a Nix-built docker-archive image to ghcr.io and sign it with cosign.
#
#   scripts/publish-image.sh <flake-attr> <ghcr-ref-without-tag> [extra-tag...]
#   e.g. scripts/publish-image.sh image-aluda-app ghcr.io/jvishnefske/aluda-app
#
# The image is pushed as :<short git rev> (plus any extra tags), then signed by
# digest. In GitHub Actions cosign signs keyless (OIDC, needs id-token: write);
# elsewhere set COSIGN_KEY (path to a cosign key) or answer the browser prompt.
# Auth: GHCR_USER + GHCR_TOKEN (a PAT with write:packages, or GITHUB_TOKEN).
# Prints "<ref>@<digest>" on the last line.
set -euo pipefail
attr=${1:?flake attr}
repo=${2:?ghcr ref}
shift 2
rev=$(git rev-parse --short HEAD)
[ -z "$(git status --porcelain)" ] || { echo "dirty tree: tag would not track source" >&2; exit 1; }
nixrun() { nix run "nixpkgs/nixos-26.05#$1" -- "${@:2}"; }

out=$(nix build ".#$attr" --no-link --print-out-paths)
digestfile=$(mktemp)
creds=()
if [ -n "${GHCR_TOKEN:-}" ]; then
  creds=(--dest-creds "${GHCR_USER:?GHCR_USER}:${GHCR_TOKEN}")
fi
nixrun skopeo copy --digestfile "$digestfile" "${creds[@]}" \
  "docker-archive:$out" "docker://$repo:$rev"
digest=$(cat "$digestfile")
for t in "$@"; do
  nixrun skopeo copy "${creds[@]}" "docker://$repo@$digest" "docker://$repo:$t"
done

sign=(--yes)
if [ -n "${COSIGN_KEY:-}" ]; then sign+=(--key "$COSIGN_KEY"); fi
if [ -n "${GHCR_TOKEN:-}" ]; then
  # cosign reads registry creds from the docker config.
  DOCKER_CONFIG=$(mktemp -d)
  export DOCKER_CONFIG
  printf '{"auths":{"ghcr.io":{"auth":"%s"}}}' \
    "$(printf '%s:%s' "$GHCR_USER" "$GHCR_TOKEN" | base64 -w0)" >"$DOCKER_CONFIG/config.json"
fi
nixrun cosign sign "${sign[@]}" "$repo@$digest"
echo "$repo@$digest"
