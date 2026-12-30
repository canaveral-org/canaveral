#!/usr/bin/env bash
# One independent boot/provision waiter. The caller monitors all six processes.
set -euo pipefail
address=$1
slot=$2
guest=$3
step() { printf '%s\n' "$1" >"$guest/step"; }
step ssh
for attempt in {1..75}; do
  if "$CVL_SSH" "$address" true >"$guest/ssh.log" 2>&1; then break; fi
  ((attempt < 75)) || exit 1
  sleep 2
done
step cloud-init
status=0
"$CVL_SSH" "$address" timeout 180 sudo -n cloud-init status --wait --long >"$guest/cloud-init.log" 2>&1 || status=$?
if ((status == 2)); then
  printf 'Cloud-init reported recoverable warnings.\n' >>"$guest/cloud-init.log"
elif ((status != 0)); then
  exit "$status"
fi
step apt
packages=(jq ca-certificates iproute2 wireguard-tools)
if ((slot >= 4)); then packages+=(iputils-arping conntrack nftables e2fsprogs mount util-linux); fi
if ((slot >= 4)) && [[ ${CVL_CHOICE:-} == J ]]; then packages+=(curl); fi
"$CVL_SSH" "$address" timeout 240 sudo -n bash -euc '
  export DEBIAN_FRONTEND=noninteractive
  apt-get -o Acquire::Retries=2 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15 update -qq
  apt-get -o Acquire::Retries=2 -y --no-install-recommends install "$@"
' bash "${packages[@]}" >"$guest/apt.log" 2>&1
step ready
