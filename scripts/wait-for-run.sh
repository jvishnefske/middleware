#!/usr/bin/env bash
# Waits for another workflow's run of a commit to finish and prints its run
# id, so a job can download that run's artifacts (the SonarCloud job in ci.yml
# takes aluda's coverage from aluda.yml this way).
#
#   scripts/wait-for-run.sh WORKFLOW_FILE SHA [TIMEOUT_MINUTES]
#
# Needs GH_TOKEN (with actions: read) and GITHUB_REPOSITORY. Exits 2 when the
# workflow has no run for the commit after five minutes (it was not
# triggered), and 1 when the run is still going at the timeout (default 120).
set -euo pipefail

workflow=$1
sha=$2
timeout=${3:-120}
deadline=$((SECONDS + timeout * 60))
appear=$((SECONDS + 300))

while :; do
    run=$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows/$workflow/runs?head_sha=$sha&per_page=1" \
        --jq '.workflow_runs[0] | select(. != null) | "\(.id) \(.status)"')
    if [[ -n $run ]]; then
        read -r id status <<< "$run"
        if [[ $status == completed ]]; then
            echo "$id"
            exit 0
        fi
    elif ((SECONDS > appear)); then
        echo "$workflow has no run for $sha" >&2
        exit 2
    fi
    if ((SECONDS > deadline)); then
        echo "$workflow is still running for $sha after $timeout minutes" >&2
        exit 1
    fi
    sleep 30
done
