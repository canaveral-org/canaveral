#!/usr/bin/env bash
set -euo pipefail
host=$1
shift
[[ $host =~ ^172\.30\.57\.1[1-6]$ ]] || exit 2
printf -v command '%q ' "$@"
exec ssh -i "${CVL_SSH_KEY:?}" -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  -o "UserKnownHostsFile=${CVL_SSH_HOSTS:?}" -o ConnectTimeout=3 -T "lab@$host" "$command"
