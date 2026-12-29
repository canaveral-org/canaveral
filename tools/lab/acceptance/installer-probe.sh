#!/usr/bin/env bash
# This script is streamed into an owned, disposable lab guest by run.sh.
set -euo pipefail
umask 077
mode=$1
slot=$2
case "$mode:$slot" in
  bootstrap:1|control-join:2|control-join:3) ;;
  *) exit 2 ;;
esac
[[ $EUID == 0 && $(uname -s) == Linux && $(hostname -s) == "cvl-lab-acc$slot" ]] || exit 2
[[ -f /etc/canaveral-lab-guest && ! -L /etc/canaveral-lab-guest ]] || exit 2
systemd-detect-virt --vm --quiet || exit 2
[[ ! -e /var/lib/.canaveral-core-install.json && ! -L /var/lib/.canaveral-core-install.json ]] || exit 2
scratch=$(mktemp -d /var/tmp/cvl-acceptance-probe.XXXXXXXX)
trap 'rm -rf -- "$scratch"' EXIT
# A replicated control requires replication and enrolment listeners. The API
# can remain on loopback because this probe neither enrols nor starts work.
address=$(ip -4 -o addr show scope global | awk '$4 ~ /^192\.168\.104\./ {split($4, a, "/"); print a[1]; exit}')
[[ -n $address ]] || exit 3
network=$(jq -cn --arg replication "$address:18444" --arg enrolment "$address:18443" \
  '{replication_bind:$replication,enrolment_bind:$enrolment}')
options=(--mode "$mode" --network-config "$network" --runtime containers)
if [[ $mode == control-join ]]; then options+=(--stage); fi
# A refusal here establishes an installer blocker before enrolment. Never
# print raw installer output, which can include setup information.
if /opt/canaveral-lab/target/release/canaverald install "${options[@]}" >"$scratch/install.log" 2>&1; then
  [[ -x /usr/lib/canaveral-core/canaverald ]] || exit 5
  if [[ $mode == bootstrap ]]; then systemctl is-active --quiet canaveral-core.service || exit 5; fi
  exit 0
fi
if grep -Fq 'a container runtime needs host-join and a managed mesh' "$scratch/install.log"; then
  exit 42
fi
exit 4
