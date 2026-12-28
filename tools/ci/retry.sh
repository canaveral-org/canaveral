#!/usr/bin/env bash
# Runs a download three times before it fails. One lost connection would
# otherwise cost a pull request its place in the merge queue.
set -uo pipefail
for pause in ${RETRY_PAUSES-5 15} last; do
  status=0
  "$@" || status=$?
  [[ $status != 0 && $pause != last ]] || exit "$status"
  echo "::warning title=Download repeated::'$*' failed with status $status and runs again in $pause seconds."
  sleep "$pause"
done
