#!/usr/bin/env bash
# This repository is a product; the site it happens to be deployed to is one
# deployment of it. So nothing tracked here may name that site. Addresses
# come from the environment or from config at run time -- MW_AUTH_ISSUER,
# MW_ADMIN_URL, MW_ZENOH_ROUTER, MW_MESH_CA_SHA256, SITE_HOST -- and
# examples, tests, fixtures and runbooks use the RFC 2606 names reserved for
# the purpose (example.com, example.org) or a parameter the reader fills in.
#
# Fails when any tracked file names the site. The bare owner name is NOT
# banned: `github.com/jvishnefske/...` is this repository's own account and
# appears in flake inputs, CI workflow references and the README. The
# pattern therefore matches the name only where it is NOT preceded by the
# `j` that makes it the account, which catches every form the site has
# appeared in:
#
#   vishnefske.com            a host
#   apps/vishnefske/...       a path in the deployment repository
#   realms/vishnefske         an OpenID Connect issuer
#   vishnefske-edge           an organisation name in a certificate subject
#   <x>.vishnefske.svc....    a Kubernetes service name
#
# One grep over the tracked files, so it costs no more than a checkout.
set -euo pipefail
cd "$(dirname "$0")/.."

# The only allowlist entry: this file, which has to spell the name in order
# to look for it. Keep it empty otherwise -- a new exclusion here is a new
# place the site can hide.
exclude=(
  ':!scripts/check-site-agnostic.sh'
)

# Not preceded by `j`: see above. Case-insensitive, so `Vishnefske` in prose
# is caught too, and `[^j]` under -i excludes `J` as well.
pattern='(^|[^j])vishnefske'

if hits=$(git grep --untracked -n -I -i -E "$pattern" -- . "${exclude[@]}"); then
  echo "FAIL: this repository must not name the deployment site." >&2
  echo "Use an environment variable, or an RFC 2606 name (example.com):" >&2
  echo "$hits" >&2
  exit 1
fi

echo "OK: no site name outside the owner's own repository URLs"
