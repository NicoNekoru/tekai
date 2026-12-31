#!/usr/bin/env bash
# Wait for an artifact that another job of this run uploads:
#   ci_wait_for_artifact.sh ARTIFACT JOB-NAME
# Gives up when that job ends without having uploaded it.
set -euo pipefail
artifact="${1:?artifact}"
job="${2:?job name}"
run="repos/${GITHUB_REPOSITORY:?}/actions/runs/${GITHUB_RUN_ID:?}"
while true; do
  # Read the job first. If it had already ended, its artifact is visible below.
  state="$(gh api "$run/jobs?per_page=100" --jq ".jobs[] | select(.name == \"$job\") | .status" || true)"
  count="$(gh api "$run/artifacts?name=$artifact" --jq .total_count || true)"
  if [[ "${count:-0}" -gt 0 ]]; then exit 0; fi
  if [[ "$state" == completed ]]; then
    echo "'$job' ended without uploading $artifact" >&2
    exit 1
  fi
  sleep 3
done
