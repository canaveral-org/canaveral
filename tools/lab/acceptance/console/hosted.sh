#!/usr/bin/env bash
set -euo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_OS:-} == Linux && ${ImageOS:-} == ubuntu24 ]]
case "${CVL_CHOICE:?}" in
  accounts|clusters|looks|screens|services|trouble|upgrade)
    export CVL_CLUSTER_SCRIPT=$here/cluster.sh CVL_GROUP_SCRIPT=$here/group.sh
    export CVL_BUILD_DIR="${RUNNER_TEMP:?}/cvl-console-binaries"
    exec timeout --kill-after=20s 24m bash "$here/../hosted.sh"
    ;;
  package)
    exec timeout --kill-after=20s 24m bash "$here/group.sh" "$CVL_CHOICE"
    ;;
  *) exit 2 ;;
esac
