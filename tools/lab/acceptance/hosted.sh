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
report=${CVL_RESULTS:-$RUNNER_TEMP/cvl-acceptance-results.jsonl}
choice=${CVL_CHOICE:?}
cluster_script=${CVL_CLUSTER_SCRIPT:-$here/cluster.sh}
group_script=${CVL_GROUP_SCRIPT:-$here/groups.sh}
controls=${CVL_CONTROL_NODES:-3}
hosts=${CVL_HOST_NODES:-3}
[[ $controls =~ ^[1-3]$ && $hosts =~ ^[0-3]$ ]] || exit 2
if [[ $group_script == "$here/groups.sh" ]]; then
  case "$choice" in [A-M] | guests) ;; *) exit 2 ;; esac
else
  [[ $choice =~ ^[a-z][a-z-]*$ ]] || exit 2
fi
guest_count=$((controls + hosts))
quick=false
[[ $choice != guests ]] || quick=true
export CVL_CHOICE=$choice
scratch=$(mktemp -d "$RUNNER_TEMP/cvl-acceptance.XXXXXXXX")
: >"$report"
exec 3>>"$report" 4>&1
phase=kvm
bridge=cvlacc0
subnet=172.30.57
registry=192.31.196.1
made_bridge=false
forward_saved=
wan=
taps=()
pids=()
vms=()
waiters=()
failed_guest=
sample_guest() {
  local address=$1
  # One SSH session per guest. Reconnect after the reboot and loss checks.
  while :; do
    "$CVL_SSH" "$address" sudo -n bash -c '
      while :; do
        printf "sample %s " "$(date -u +%T)"
        cut -d" " -f1-3 /proc/loadavg | sed "s/^/load=/"
        awk "/^Mem(Total|Available):/ {print}" /proc/meminfo
        for resource in cpu io memory; do
          sed "s/^/pressure-$resource /" "/proc/pressure/$resource"
        done
        jq -r '\''.raftLeader |
          if .status == "known" then "leader \(.term) \(.nodeId)" else "leader unknown" end'\'' \
          /run/canaveral-core/status.json 2>/dev/null || echo "leader unknown"
        sleep 10
      done
    ' </dev/null
    sleep 5
  done
}
# shellcheck disable=SC2329 # Invoked by the EXIT trap.
cleanup() {
  local status=$? pid tap
  trap - EXIT
  set +e
  if ((status != 0)); then
    printf '{"preflight":"%s","status":"fail","exit":%d}\n' "$phase" "$status" >&3
    echo "Hosted acceptance stopped in phase $phase${failed_guest:+ at $failed_guest}." >&2
    for ((slot = 1; slot <= guest_count; slot++)); do
      guest=$scratch/n$slot
      [[ -d $guest ]] || continue
      alive=false
      # A guest that lost its power runs in another process since.
      if [[ -s $guest/qemu.pid ]] && kill -0 "$(cat "$guest/qemu.pid")" 2>/dev/null; then alive=true; fi
      step=not-started
      if [[ -s $guest/step ]]; then step=$(cat "$guest/step"); fi
      printf 'guest=%s.%d step=%s qemu_alive=%s\n' "$subnet" "$((slot + 10))" "$step" "$alive" >&2
      if [[ -s $guest/pressure.log ]]; then
        awk '/^leader / {
          if ($2 == "unknown") { unknown++; next }
          key = $2 " " $3; if (seen && key != previous) changes++; seen++; previous = key
        } END {printf "leader_changes_sampled=%d leader_samples_known=%d leader_samples_unknown=%d\n", changes, seen, unknown}' \
          "$guest/pressure.log" >&2
        node "$here/diagnostics.mjs" "$guest/pressure.log" >&2
      fi
      if [[ $phase == guests ]] || ! $alive; then
        node "$here/diagnostics.mjs" "$guest"/{qemu,serial,ssh,cloud-init,apt}.log >&2
      fi
      if $alive && [[ $phase == cluster || $phase == groups ]]; then
        timeout 15 "$CVL_SSH" "$subnet.$((slot + 10))" sudo -n journalctl --no-pager -n 50 \
          -u canaveral-core.service -u canaveral-executor.service -u canaveral-containerd.service \
          </dev/null >"$guest/daemon.log" 2>&1
        node "$here/diagnostics.mjs" "$guest/daemon.log" >&2
        if [[ $choice == K && $slot == 4 ]]; then
          timeout 15 "$CVL_SSH" "$subnet.$((slot + 10))" sudo -n journalctl --no-pager -n 50 \
            -u cvl-acceptance-microvm.service </dev/null >"$guest/microvm.log" 2>&1
          node "$here/diagnostics.mjs" "$guest/microvm.log" >&2
        fi
      fi
    done
    node "$here/diagnostics.mjs" "$scratch"/{registry,cluster}.log "$scratch"/group-*.log >&2
  fi
  if [[ -s ${CVL_RENEWAL_TRACE:-} ]]; then cat "$CVL_RENEWAL_TRACE"; fi
  for pid in ${waiters[@]+"${waiters[@]}"}; do kill "$pid" 2>/dev/null; done
  for pid in ${pids[@]+"${pids[@]}"}; do kill "$pid" 2>/dev/null; done
  for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" 2>/dev/null; done
  for guest in "$scratch"/n*/qemu.pid; do
    if [[ -f $guest ]]; then
      pid=$(cat "$guest")
      if [[ $(ps -p "$pid" -o comm=) == *qemu-system-x86* ]]; then kill "$pid" 2>/dev/null; fi
    fi
  done
  if $made_bridge; then
    sudo -n iptables -D FORWARD -i "$bridge" -o "$bridge" -s "$subnet.0/24" -d "$subnet.0/24" -j ACCEPT 2>/dev/null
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
[[ -c /dev/kvm ]]
if ! $quick; then
  phase='staged binaries'
  : "${CVL_BUILD_DIR:?}"
  [[ -x $CVL_BUILD_DIR/canaverald && -x $CVL_BUILD_DIR/canaveral ]]
  if [[ $choice == H ]]; then
    [[ -x $RUNNER_TEMP/cvl-upgrade-build/canaverald-next && -s $RUNNER_TEMP/cvl-upgrade-build/version ]]
  fi
  phase=kvm
fi
# udev sets the device back to its own rule on the next event, so a plain ACL
# is gone after the first guest. This machine is thrown away afterwards.
if [[ ! -r /dev/kvm || ! -w /dev/kvm ]]; then
  echo 'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"' |
    sudo -n tee /etc/udev/rules.d/99-cvl-acceptance-kvm.rules >/dev/null
  sudo -n udevadm control --reload-rules
  sudo -n udevadm trigger --name-match=kvm
  sudo -n udevadm settle
fi
[[ -r /dev/kvm && -w /dev/kvm ]]

phase=image
image=ubuntu-24.04-server-cloudimg-amd64.img
curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --max-time 240 \
  "https://cloud-images.ubuntu.com/releases/noble/release-20261017/$image" -o "$scratch/$image"
(cd "$scratch" && printf '%s  %s\n' 04e8f2461a16a44e78a370284471f29616cdd9baf1893df25807b71f985b6c94 "$image" | sha256sum -c --status)
ssh-keygen -q -t ed25519 -N '' -f "$scratch/key"
export CVL_MASK=$here/mask.sh
bash "$CVL_MASK" <"$scratch/key"
export CVL_SSH_KEY=$scratch/key CVL_SSH_HOSTS=$scratch/known-hosts
export CVL_SSH=$here/ssh.sh CVL_POWER=$here/power.sh CVL_TEST_TMP=$scratch CVL_RESULTS=$report
nodes=()
for ((slot = 1; slot <= guest_count; slot++)); do nodes+=("$subnet.$((slot + 10))"); done
export CVL_NODES="${nodes[*]}"
if ! $quick; then
  export CVL_CLI=$CVL_BUILD_DIR/canaveral CVL_DAEMON=$CVL_BUILD_DIR/canaverald
fi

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
sudo -n iptables -I FORWARD -i "$bridge" -o "$bridge" -s "$subnet.0/24" -d "$subnet.0/24" -j ACCEPT
sudo -n iptables -t nat -A POSTROUTING -s "$subnet.0/24" -o "$wan" -j MASQUERADE

if ! $quick; then
  if [[ $choice == E ]]; then
    phase='PostgreSQL packages'
    sudo -n apt-get install -y --no-install-recommends postgresql-16 postgresql-client-16
  fi
  phase=registry
  export CVL_REGISTRY=$scratch/registry
  export CVL_IMAGE
  CVL_IMAGE=$(bash "$here/registry.sh" "$CVL_REGISTRY")
  for key in ca authority registry; do bash "$CVL_MASK" <"$CVL_REGISTRY/$key.key"; done
  # The first certificate is short, so group F also sees a forced renewal. An
  # order needs every host of the hostname. Groups I and M switch a host off,
  # so their first certificate has to outlast the outage.
  leaf_seconds=150
  [[ $choice != [IM] ]] || leaf_seconds=3600
  # The fixture also binds DNS on port 53. Keep its process unprivileged.
  cp -- "$(command -v node)" "$scratch/fixture-node"
  sudo -n setcap cap_net_bind_service=ep "$scratch/fixture-node"
  "$scratch/fixture-node" "$here/../https/outside.mjs" "$CVL_REGISTRY" "$subnet.1" "$registry" "$leaf_seconds" >"$scratch/registry.log" 2>&1 &
  pids+=("$!")
  for attempt in {1..20}; do
    if curl --silent --fail --max-time 2 --cacert "$CVL_REGISTRY/ca.pem" \
      --resolve "registry.example.com:5000:$registry" https://registry.example.com:5000/v2/ >/dev/null; then break; fi
    ((attempt < 20)) || exit 1
    sleep 1
  done
  if [[ $choice == L ]]; then
    export CVL_RELEASE_REGISTRY_ADDR=$registry
    node "$here/release-registry.mjs" "$CVL_REGISTRY" "$registry" >"$scratch/release-registry.log" 2>&1 &
    pids+=("$!")
    for attempt in {1..20}; do
      if curl --silent --fail --max-time 2 --cacert "$CVL_REGISTRY/ca.pem" \
        --resolve "registry.example.com:5001:$registry" https://registry.example.com:5001/v2/ >/dev/null; then break; fi
      ((attempt < 20)) || exit 1
      sleep 1
    done
  fi
fi

phase=guests
export CVL_HOST_CPUS=1
case "$choice" in A | G | H | L) CVL_HOST_CPUS=2 ;; esac
cache=unsafe
# Keep the production guest flush semantics in data, node-loss and upgrade
# rehearsals. In G, power.sh kills QEMU while the runner stays up.
case "$choice" in B | G | H | I | J | L | M) cache=writeback ;; esac
slot=0
for address in $CVL_NODES; do
  slot=$((slot + 1))
  guest=$scratch/n$slot
  mkdir "$guest"
  memory=3072
  cpus=$CVL_HOST_CPUS
  if [[ $choice == K && $slot == 4 ]]; then cpus=3; fi
  if ((slot <= controls)); then
    memory=1400
    cpus=1
  fi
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
  bash "$CVL_MASK" <"$guest/host-key"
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
  } >"$guest/user-data"
  cloud-localds --network-config="$guest/network-config" "$guest/seed.img" "$guest/user-data" "$guest/meta-data" >"$guest/seed.log" 2>&1
  qemu-img create -q -f qcow2 -F qcow2 -b "$scratch/$image" "$guest/root.qcow2" 16G
  qemu-system-x86_64 -enable-kvm -cpu host -smp "$cpus" -m "$memory" -display none -monitor none -serial "file:$guest/serial.log" \
    -drive "file=$guest/root.qcow2,if=virtio,format=qcow2,discard=unmap,cache=$cache" \
    -drive "file=$guest/seed.img,if=virtio,format=raw,readonly=on" \
    -netdev "tap,id=nic,ifname=$tap,script=no,downscript=no" -device "virtio-net-pci,netdev=nic,mac=$mac" >"$guest/qemu.log" 2>&1 &
  pids+=("$!")
  vms[slot]=$!
  printf '%d\n' "${vms[slot]}" >"$guest/qemu.pid"
  bash "$here/guest-ready.sh" "$address" "$slot" "$guest" &
  waiters[slot]=$!
done
while :; do
  complete=0
  for ((slot = 1; slot <= guest_count; slot++)); do
    failed_guest="$subnet.$((slot + 10))"
    if ! kill -0 "${vms[slot]}" 2>/dev/null; then
      printf 'QEMU exited while waiting for guest %s.\n' "$failed_guest" >&2
      exit 1
    fi
    if ! kill -0 "${waiters[slot]}" 2>/dev/null; then
      wait "${waiters[slot]}"
      complete=$((complete + 1))
    fi
  done
  ((complete == guest_count)) && break
  sleep 1
done
printf '{"preflight":"guests","status":"pass","controls":%d,"hosts":%d}\n' "$controls" "$hosts" >&3
failed_guest=
if $quick; then exit 0; fi
phase='guest network'
for address in $CVL_NODES; do
  failed_guest=$address
  "$CVL_SSH" "$address" sudo -n tee /usr/local/share/ca-certificates/cvl-acceptance.crt <"$CVL_REGISTRY/ca.pem" >/dev/null
  "$CVL_SSH" "$address" sudo -n update-ca-certificates >/dev/null 2>&1
  printf '%s registry.example.com\n' "$registry" | "$CVL_SSH" "$address" sudo -n tee -a /etc/hosts >/dev/null
  "$CVL_SSH" "$address" sudo -n sysctl -qw net.ipv4.ip_forward=1
  printf 'net.ipv4.ip_forward = 1\n' | "$CVL_SSH" "$address" sudo -n tee /etc/sysctl.d/90-cvl-acceptance.conf >/dev/null
done
failed_guest=

phase=cluster
for ((slot = 1; slot <= guest_count; slot++)); do
  sample_guest "$subnet.$((slot + 10))" >"$scratch/n$slot/pressure.log" 2>&1 &
  pids+=("$!")
done
export CVL_PORT=19440 CVL_SESSION=$scratch/session.json
if [[ $choice == J ]]; then export CVL_RENEWAL_TRACE=$scratch/renewal-trace.log; fi
if [[ $cluster_script == "$here/cluster.sh" ]]; then
  ssh -i "$CVL_SSH_KEY" -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
    -o "UserKnownHostsFile=$CVL_SSH_HOSTS" -o ExitOnForwardFailure=yes -N \
    -L "127.0.0.1:$CVL_PORT:127.0.0.1:$CVL_PORT" "lab@$subnet.11" >"$scratch/api-tunnel.log" 2>&1 &
  pids+=("$!")
  export CVL_API_TUNNEL=$!
fi
bash "$cluster_script" >"$scratch/cluster.log" 2>&1
printf '{"preflight":"installed cluster","status":"pass","voters":%d,"containerHosts":%d}\n' "$controls" "$hosts" >&3
if [[ $choice == K ]]; then
  phase='nested KVM probe'
  status=0
  nested_host=$(sed -n '4p' "$CVL_TEST_TMP/nodes.tsv" | cut -f1)
  bash "$here/priority-kvm.sh" "$nested_host" "$scratch" >"$scratch/group-K.log" 2>&1 || status=$?
  case "$status" in
    0) printf '{"preflight":"nested KVM in installed host","status":"pass"}\n' >&3 ;;
    77)
      node "$here/results.mjs" K 'nested KVM unavailable in the installed host' >&3
      phase='runner microVM fallback'
      bash "$here/../../ci/microvm-fixture.sh" --priority-only >"$scratch/group-K.log" 2>&1
      # Only the trial's own bounded evidence goes into the public results.
      evidence=$(sed -n 's/^.*priority-trial-runner //p' "$scratch/group-K.log" |
        jq -cse 'select(length == 1) | .[0] |
          select(.sameLease == true and .filesKept == true and .equalInterruptions == 0) |
          {noticeSeenAt,noticeDeadline,pauseSeenAt,higherAdmittedAt,resumedAt,bootBefore,bootAfter,sameLease,filesKept,equalInterruptions}')
      jq -cn --arg measurement "$evidence" \
        '{preflight:"runner microVM fallback",status:"pass",measurement:$measurement}' | tee -a /dev/fd/3 >&4
      exit 0
      ;;
    *) exit "$status" ;;
  esac
fi
phase=groups
bash "$group_script" "$choice" >"$scratch/group-$choice.log" 2>&1
if [[ $choice == K ]]; then jq -c 'select(.group == "K")' "$report" >&4; fi
