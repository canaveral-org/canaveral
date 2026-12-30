#!/usr/bin/env bash
set -euo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
group=$1
export CVL_DESK_REPORT="${CVL_DESK_ARTIFACTS:?}/results.jsonl"
mkdir -p "$CVL_DESK_ARTIFACTS"
exec dbus-run-session -- node "$here/run.mjs" "$group" "${CVL_DESK_DISPLAY:?}"
