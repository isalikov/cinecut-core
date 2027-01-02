#!/usr/bin/env bash
# Starts the jobs of a CI run again that GitHub never gave a machine (Apple silicon is often short:
# the job is cancelled after 15 minutes without a single step). A job that ran and failed is left as
# it is, and so is a run that is no longer the newest of its branch. Needs `gh` and GITHUB_REPOSITORY.
# Used by .github/workflows/ci-retry.yml:  scripts/ci_retry.sh RUN_ID
#   CI_RETRY_TRIES  how often at most (6)      CI_RETRY_PAUSE  seconds between two looks (60)
#   CI_RETRY_DRY=1  only say what would be done
set -euo pipefail

run=${1:?usage: ci_retry.sh RUN_ID}
runs="repos/${GITHUB_REPOSITORY:?}/actions/runs"
tries=${CI_RETRY_TRIES:-6}
pause=${CI_RETRY_PAUSE:-60}

field() { gh api "$runs/$run" --jq "$1"; }

for ((try = 1; try <= tries; try++)); do
  # "steps name" of every job that did not end well.
  bad=$(gh api "$runs/$run/jobs?per_page=100" --jq \
    '.jobs[] | select(.conclusion | IN("success", "skipped", "neutral") | not) | "\(.steps | length) \(.name)"')
  if [ -z "$bad" ]; then
    echo "every job of run $run is green"
    exit 0
  fi
  if ran=$(grep -v '^0 ' <<<"$bad"); then
    echo "not started again, these jobs ran and failed (steps, name):"
    echo "$ran"
    exit 0
  fi

  workflow=$(field .workflow_id) branch=$(field .head_branch) event=$(field .event)
  newest=$(gh api --method GET "repos/$GITHUB_REPOSITORY/actions/workflows/$workflow/runs" \
    -f branch="$branch" -f event="$event" -F per_page=1 --jq '.workflow_runs[0].id')
  if [ "$newest" != "$run" ]; then
    echo "not started again: run $newest of the same branch is newer"
    exit 0
  fi

  echo "try $try of $tries, never got a machine: ${bad//$'\n'/, }"
  [ -z "${CI_RETRY_DRY:-}" ] || exit 0
  attempt=$(field .run_attempt)
  gh api --method POST "$runs/$run/rerun-failed-jobs" >/dev/null
  # A failed look (the network, GitHub) is only repeated at the next one.
  until [ "$(field "select(.run_attempt > $attempt) | .status" || true)" = completed ]; do
    sleep "$pause"
  done
done
echo "no more tries: see run $run"
