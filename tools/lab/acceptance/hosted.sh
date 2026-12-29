#!/usr/bin/env bash
# Disposable hosted runner only. Keep the report separate from guest logs and keys.
set -euo pipefail
umask 077
export LC_ALL=C
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_OS:-} == Linux && ${ImageOS:-} == ubuntu24 && $(uname -m) == x86_64 ]] || {
  echo 'The hosted rehearsal requires an Ubuntu 24.04 GitHub-hosted runner.' >&2
  exit 2
}
here=$(cd "$(dirname "$0")" && pwd -P)
: "${RUNNER_TEMP:?}"
report=$RUNNER_TEMP/cvl-acceptance-results.jsonl
scratch=$(mktemp -d "$RUNNER_TEMP/cvl-acceptance.XXXXXXXX")
: >"$report"
exec 3>>"$report"
choice=${CVL_CHOICE:-}
if [[ -z $choice ]]; then
  case "${CVL_BRANCH:-}" in
    *-a|*-b|*-c|*-d|*-e|*-f|*-g|*-h) choice=${CVL_BRANCH##*-}; choice=${choice^^} ;;
    *-promotion) choice=promotion ;;
    *) choice=all ;;
  esac
fi
case "$choice" in all|A|B|C|D|E|F|G|H|promotion) ;; *) exit 2 ;; esac
export CVL_CHOICE=$choice
phase=kvm
bridge=cvlacc0
subnet=172.30.57
registry=192.31.196.1
made_bridge=false
forward_saved=
wan=
taps=()
pids=()
# shellcheck disable=SC2329 # Invoked by the EXIT trap.
cleanup() {
  local status=$? pid tap guest
  trap - EXIT
  set +e
  if ((status != 0)); then
    printf '{"preflight":"%s","status":"fail","exit":%d}\n' "$phase" "$status" >&3
    echo "Hosted acceptance stopped in phase $phase." >&2
  fi
  for pid in ${pids[@]+"${pids[@]}"}; do kill "$pid" 2>/dev/null; done
  for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" 2>/dev/null; done
  for guest in "$scratch"/n*/qemu.pid; do
    if [[ -f $guest ]]; then kill "$(cat "$guest")" 2>/dev/null; fi
  done
  if $made_bridge; then
    sudo -n iptables -D FORWARD -i "$bridge" -o "$wan" -s "$subnet.0/24" -j ACCEPT 2>/dev/null
    sudo -n iptables -D FORWARD -i "$wan" -o "$bridge" -d "$subnet.0/24" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT 2>/dev/null
    sudo -n iptables -D FORWARD -o "$bridge" ! -i "$bridge" -j DROP 2>/dev/null
    sudo -n iptables -t nat -D POSTROUTING -s "$subnet.0/24" -o "$wan" -j MASQUERADE 2>/dev/null
    for tap in ${taps[@]+"${taps[@]}"}; do sudo -n ip link delete "$tap" 2>/dev/null; done
    sudo -n ip link delete "$bridge" 2>/dev/null
    if [[ -n $forward_saved ]]; then sudo -n sysctl -qw "net.ipv4.ip_forward=$forward_saved"; fi
  fi
  rm -rf -- "$scratch"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
[[ -c /dev/kvm && -x target/debug/canaverald && -x target/debug/canaveral ]]
if [[ ! -r /dev/kvm || ! -w /dev/kvm ]]; then sudo -n setfacl -m "u:$(id -un):rw" /dev/kvm; fi
[[ -r /dev/kvm && -w /dev/kvm ]]

phase=image
image=ubuntu-24.04-server-cloudimg-amd64.img
curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --max-time 240 \
  "https://cloud-images.ubuntu.com/releases/noble/release-20261017/$image" -o "$scratch/$image"
( cd "$scratch" && printf '%s  %s\n' 04e8f2461a16a44e78a370284471f29616cdd9baf1893df25807b71f985b6c94 "$image" | sha256sum -c --status )
ssh-keygen -q -t ed25519 -N '' -f "$scratch/key"
export CVL_SSH_KEY=$scratch/key CVL_SSH_HOSTS=$scratch/known-hosts
export CVL_POWER=$here/power.sh CVL_SSH=$here/ssh.sh CVL_TEST_TMP=$scratch CVL_RESULTS=$report
export CVL_NODES="$subnet.11 $subnet.12 $subnet.13 $subnet.14 $subnet.15 $subnet.16"
export CVL_CLI=$PWD/target/debug/canaveral CVL_DAEMON=$PWD/target/debug/canaverald

phase=bridge
wan=$(ip -4 route show default | awk 'NR == 1 {print $5}')
[[ -n $wan && $wan != "$bridge" ]]
sudo -n ip link add "$bridge" type bridge
made_bridge=true
sudo -n ip addr add "$subnet.1/24" dev "$bridge"
sudo -n ip addr add "$registry/32" dev "$bridge"
sudo -n ip link set "$bridge" up
forward_saved=$(sysctl -n net.ipv4.ip_forward)
sudo -n sysctl -qw net.ipv4.ip_forward=1
sudo -n iptables -I FORWARD -o "$bridge" ! -i "$bridge" -j DROP
sudo -n iptables -I FORWARD -i "$wan" -o "$bridge" -d "$subnet.0/24" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
sudo -n iptables -I FORWARD -i "$bridge" -o "$wan" -s "$subnet.0/24" -j ACCEPT
sudo -n iptables -t nat -A POSTROUTING -s "$subnet.0/24" -o "$wan" -j MASQUERADE

phase=registry
export CVL_REGISTRY=$scratch/registry
export CVL_IMAGE
CVL_IMAGE=$(bash "$here/registry.sh" "$CVL_REGISTRY")
# The fixture also binds DNS on port 53. Keep its process unprivileged.
cp -- "$(command -v node)" "$scratch/fixture-node"
sudo -n setcap cap_net_bind_service=ep "$scratch/fixture-node"
"$scratch/fixture-node" "$here/../https/outside.mjs" "$CVL_REGISTRY" "$subnet.1" "$registry" >"$scratch/registry.log" 2>&1 &
pids+=("$!")
for attempt in {1..20}; do
  if curl --silent --fail --max-time 2 --cacert "$CVL_REGISTRY/ca.pem" \
    --resolve "registry.example.com:5000:$registry" https://registry.example.com:5000/v2/ >/dev/null; then break; fi
  ((attempt < 20)) || exit 1
  sleep 1
done

phase=guests
slot=0
for address in $CVL_NODES; do
  slot=$((slot + 1))
  guest=$scratch/n$slot
  mkdir "$guest"
  tap=cvlacc$slot
  sudo -n ip tuntap add "$tap" mode tap user "$(id -un)"
  taps+=("$tap")
  sudo -n ip link set "$tap" master "$bridge"
  sudo -n ip link set "$tap" up
  printf -v mac '52:54:00:57:00:%02x' "$slot"
  printf 'instance-id: acceptance-%s\nlocal-hostname: acceptance-%s\n' "$slot" "$slot" >"$guest/meta-data"
  cat >"$guest/network-config" <<NETWORK
version: 2
ethernets:
  uplink:
    match: {macaddress: "$mac"}
    addresses: [$address/24]
    routes: [{to: default, via: $subnet.1}]
    nameservers: {addresses: [1.1.1.1, 8.8.8.8]}
NETWORK
  ssh-keygen -q -t ed25519 -N '' -f "$guest/host-key"
  printf '%s %s\n' "$address" "$(cut -d' ' -f1-2 "$guest/host-key.pub")" >>"$CVL_SSH_HOSTS"
  {
    cat <<CLOUD
#cloud-config
ssh_deletekeys: false
ssh_pwauth: false
users:
  - name: lab
    shell: /bin/bash
    sudo: ALL=(ALL) NOPASSWD:ALL
    ssh_authorized_keys: ["$(cat "$scratch/key.pub")"]
ssh_keys:
  ed25519_private: |
CLOUD
    sed 's/^/    /' "$guest/host-key"
    printf '  ed25519_public: "%s"\n' "$(cat "$guest/host-key.pub")"
    cat <<'CLOUD'
package_update: true
packages: [ca-certificates, jq, iproute2, iputils-arping, wireguard-tools, conntrack, nftables, e2fsprogs, util-linux]
CLOUD
  } >"$guest/user-data"
  cloud-localds --network-config="$guest/network-config" "$guest/seed.img" "$guest/user-data" "$guest/meta-data" >"$guest/seed.log" 2>&1
  qemu-img create -q -f qcow2 -F qcow2 -b "$scratch/$image" "$guest/root.qcow2" 16G
  bash "$CVL_POWER" on "$slot"
done
for address in $CVL_NODES; do
  for attempt in {1..90}; do
    if "$CVL_SSH" "$address" true > /dev/null 2>&1; then break; fi
    ((attempt < 90)) || exit 1
    sleep 2
  done
  "$CVL_SSH" "$address" timeout 300 sudo -n cloud-init status --wait >"$scratch/cloud-init.log" 2>&1
  "$CVL_SSH" "$address" sudo -n tee /usr/local/share/ca-certificates/cvl-acceptance.crt <"$CVL_REGISTRY/ca.pem" >/dev/null
  "$CVL_SSH" "$address" sudo -n update-ca-certificates >/dev/null 2>&1
  printf '%s registry.example.com\n' "$registry" | "$CVL_SSH" "$address" sudo -n tee -a /etc/hosts >/dev/null
  "$CVL_SSH" "$address" sudo -n sysctl -qw net.ipv4.ip_forward=1
  printf 'net.ipv4.ip_forward = 1\n' | "$CVL_SSH" "$address" sudo -n tee /etc/sysctl.d/90-cvl-acceptance.conf >/dev/null
done
printf '{"preflight":"guests","status":"pass","controls":3,"hosts":3}\n' >&3

phase=cluster
export CVL_PORT=19440 CVL_SESSION=$scratch/session.json
ssh -i "$CVL_SSH_KEY" -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  -o "UserKnownHostsFile=$CVL_SSH_HOSTS" -o ExitOnForwardFailure=yes -N \
  -L "127.0.0.1:$CVL_PORT:127.0.0.1:$CVL_PORT" "lab@$subnet.11" >"$scratch/api-tunnel.log" 2>&1 &
pids+=("$!")
bash "$here/cluster.sh" >"$scratch/cluster.log" 2>&1
printf '{"preflight":"installed cluster","status":"pass","voters":3,"containerHosts":3}\n' >&3
phase=groups
status=0
groups=(A B C D E F G H promotion)
if [[ $choice != all ]]; then groups=("$choice"); fi
for group in "${groups[@]}"; do
  bash "$here/groups.sh" "$group" >"$scratch/group-$group.log" 2>&1 || status=1
done
exit "$status"
