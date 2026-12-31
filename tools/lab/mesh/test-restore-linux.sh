#!/usr/bin/env bash
# A cluster of real daemons loses its control node and gets it back from the
# copy of a backup that a worker keeps. Each machine is a network and mount
# namespace with an address of its own on one bridge. Two workers run real
# containers, of a service with a volume and of two without. Needs root, containerd's pinned release and mirror.gcr.io.
set -Eeuo pipefail

[[ $# == 1 && -x $1/canaverald && -x $1/canaveral ]]
[[ $EUID == 0 ]] || exec sudo -n bash "$0" "$1"
# Entering a machine leaves the current folder.
programs=$(realpath "$1") here=$(dirname "$(realpath "$0")")
daemon=$programs/canaverald client=$programs/canaveral
pins=$here/../../../src/core/compute/backends/container/runtime-pins.json
digest=${CANAVERAL_TEST_IMAGE:-sha256:5b0da975d434fb4475a57a353c505122dffbe8b066b7414a3a4391e20bc41028} # busybox 1.37
umask 077
scratch=$(mktemp -d /var/lib/canaveral-restore.XXXXXXXX)
tag=cvlr$$
net=10.213.77
cgroup=/sys/fs/cgroup/canaveral-$tag # and the name of a worker
declare -A holder=() id=()
pids=()
say() { printf '%6ds %s\n' "$SECONDS" "$*"; }
cleanup() {
  local result=$? name
  if ((result != 0)); then
    (diagnose) >&2 || true
    for log in "$scratch"/*.log; do
      printf '== %s\n' "${log##*/}" >&2
      grep -v '"level":"INFO"' "$log" | cut -c1-600 | tail -n 15 >&2 || true
    done
  fi
  # Containers outlive their containerd.
  pkill -KILL -f "$scratch/tools/containerd-shim-runc-v2" || true
  for group in "$cgroup"-*; do
    [[ -d $group ]] || continue
    echo 1 >"$group/cgroup.kill" || true
    sleep 1
    find "$group" -depth -type d -exec rmdir {} \; 2>/dev/null || true
  done
  # Everything on a machine, and with it the machine's mounts.
  for name in "${!holder[@]}"; do
    ip netns pids "$tag-$name" | xargs -r kill -KILL 2>/dev/null || true
    kill -KILL "${holder[$name]}" 2>/dev/null || true
    ip netns del "$tag-$name" 2>/dev/null || true
  done
  for pid in "${pids[@]}"; do kill -KILL "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  ip link del "$tag" 2>/dev/null || true
  nft delete table ip "$tag" 2>/dev/null || true
  for way in -i -o; do iptables -D FORWARD "$way" "$tag" -j ACCEPT 2>/dev/null || true; done
  rm -rf --one-file-system "$scratch" || result=1
  exit "$result"
}
trap cleanup EXIT
trap 'printf "Failed at line %d: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR
wait_for() {
  local limit=$((SECONDS + $1))
  shift
  until "$@"; do
    ((SECONDS < limit)) || {
      printf 'Timed out: %s\n' "$*" >&2; return 1
    }
    sleep .5
  done
}

# Machines.
ip link add "$tag" type bridge
ip addr add "$net.1/24" dev "$tag"
ip link set "$tag" up
forwarding=$(sysctl -n net.ipv4.ip_forward)
[[ $forwarding == 1 ]] || {
  echo 'Turn on net.ipv4.ip_forward first' >&2; exit 1
}
nft -f - <<N
table ip $tag {
  chain out { type nat hook postrouting priority 100; ip saddr $net.0/24 oifname != "$tag" masquerade; }
}
N
# Docker drops what a bridge of somebody else forwards.
if [[ $(iptables -S FORWARD 2>/dev/null || true) == *'-P FORWARD DROP'* ]]; then
  for way in -i -o; do iptables -I FORWARD "$way" "$tag" -j ACCEPT; done
fi
machine() {
  local name=$1 address=$2 ns=$tag-$1 dir=$scratch/$1
  mkdir -p "$dir"/{state,run,queue,host/{images,volumes,mounts,sockets}}
  ip netns add "$ns"
  ip link add "$name$$" type veth peer name lan0 netns "$ns"
  ip link set "$name$$" master "$tag" up
  ip -n "$ns" link set lo up
  ip -n "$ns" addr add "$net.$address/24" dev lan0
  ip -n "$ns" link set lan0 up
  ip -n "$ns" route add default via "$net.1"
  nsenter --net="/run/netns/$ns" sysctl -qw net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0 net.ipv4.conf.default.rp_filter=0
  if nsenter --net="/run/netns/$ns" test -e /proc/sys/net/bridge/bridge-nf-call-iptables; then
    nsenter --net="/run/netns/$ns" sysctl -qw net.bridge.bridge-nf-call-iptables=0
  fi
  # shellcheck disable=SC2016
  nsenter --net="/run/netns/$ns" unshare --mount --propagation private bash -c '
    set -e
    resolver=$(realpath -m /etc/resolv.conf)
    mount -t tmpfs -o mode=0755 tmpfs /run
    mkdir -p "$(dirname "$resolver")"
    [[ -e $resolver ]] || touch "$resolver"
    mount --bind "$1" "$resolver"
    mkdir -m 0700 /run/mesh-bpffs
    mount -t bpf -o mode=0700 bpf /run/mesh-bpffs
    touch "$2/up"; exec sleep infinity' _ "$scratch/resolv.conf" "$dir" &
  holder[$name]=$!
  wait_for 10 test -e "$dir/up"
}
# Run a command on a machine.
on() {
  local name=$1
  shift
  nsenter --target "${holder[$name]}" --net --mount -- "$@"
}
# The same for a program that stays, which then has the process of the caller.
become() {
  local name=$1
  shift
  exec nsenter --target "${holder[$name]}" --net --mount -- "$@"
}
# A machine that is gone: no power, and nobody has its address.
unplug() { ip link set "$1$$" down; }
plug() { ip link set "$1$$" up; }

cp "$(realpath /run/systemd/resolve/resolv.conf 2>/dev/null || realpath /etc/resolv.conf)" "$scratch/resolv.conf"
chmod 0644 "$scratch/resolv.conf"
mkdir "$scratch/tools"
arch=$(uname -m)
for name in containerd runc; do
  pin=$(jq -c --arg a "$arch" --arg n "$name" '.[$a][] | select(.name == $n)' "$pins")
  curl -fsSL --retry 3 -o "$scratch/$name" "$(jq -r .url <<<"$pin")"
  sha256sum -c --quiet <<<"$(jq -r .sha256 <<<"$pin")  $scratch/$name"
done
tar -xzf "$scratch/containerd" --no-same-owner --strip-components 1 -C "$scratch/tools" bin/containerd bin/ctr bin/containerd-shim-runc-v2
install -m 0755 "$scratch/runc" "$scratch/tools/runc"
version=$(jq -r --arg a "$arch" '.[$a][] | select(.name == "containerd").version' "$pins")
export PATH="$scratch/tools:$PATH"

control() { # MACHINE
  local name=$1
  become "$name" "$daemon" --output json serve --state-dir "$scratch/$name/state" --runtime-dir "$scratch/$name/run" \
    --host false --mesh-advertise 198.18.124.10:51820 --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444 --enrolment-bind 0.0.0.0:18443 \
    --enrolment-advertise "$net.10:18443" \
    --ordinary-renewal true --backup-minutes 1 >>"$scratch/$name.log" 2>&1 &
  serving=$!
  pids+=("$serving")
}
# Give a machine its place in the mesh. ADDRESS is its last number.
mesh() { # MACHINE ADDRESS NODE
  local name=$1 other peers=()
  for other in 10 11 12; do
    [[ $other == "$2" ]] || peers+=(--peer "198.18.124.$other=$net.$other")
  done
  on "$name" bash "$here/provision-linux.sh" prepare --acknowledge-host-forwarding --namespace mesh \
    --host-link mesh-host --installation "$installation" --node "$3" --endpoint "198.18.124.$2" \
    --gateway 169.254.241.1 "${peers[@]}" >"$scratch/$name-mesh.log" 2>&1
  mkdir "$scratch/$name/adapter"
  become "$name" ip netns exec mesh "$daemon" --output json mesh-worker --socket "$scratch/$name/run/mesh.sock" \
    --bpffs /run/mesh-bpffs --adapter-runtime "$scratch/$name/adapter" --inside g-in --outside g-out \
    --underlay mesh-lan >>"$scratch/$name-mesh.log" 2>&1 &
  pids+=("$!")
}
answers() { on "$1" curl -s -o /dev/null http://127.0.0.1:18080/api/v1/installation; }
at=control
cli() { on "$at" "$client" --output json --api http://127.0.0.1:18080 --session-file "$scratch/session.json" "$@"; }
diagnose() {
  local name
  for name in "${!holder[@]}"; do
    printf '== %s\n' "$name"
    local_status "$name" | jq -c '{daemonRunning, mesh, backup}'
  done
  for name in "${id[@]}"; do
    cli "${services[@]}" show "$name" | jq -c '{name: .spec.name, generation, observed, conditions, replicaSteps}'
  done
  cli "${volumes[@]}" list | jq -c '.items[]'
}
local_status() { on "$1" "$daemon" --output json status --local --state-dir "$scratch/$1/state" --runtime-dir "$scratch/$1/run"; }

machine control 10
machine w1 11
machine w2 12
control control
wait_for 30 answers control
printf 'Restore fixture operator password\n' >"$scratch/password"
cli setup --credential-file "$scratch/control/state/operator-setup.token" --password-file "$scratch/password" \
  --recovery-key-file "$scratch/recovery-key" --display-name 'Fixture operator' >"$scratch/account"
cli login "$(jq -er .id "$scratch/account")" --password-file "$scratch/password" >/dev/null
first=$(cli node list | jq -er '.items[0].id')
installation=$(cli status | jq -er '.installation.id')
mesh control 10 "$first"
org=10000000-0000-4000-8000-000000000001
project=10000000-0000-4000-8000-000000000002
cli org create fixture --id "$org" --self-owner >/dev/null
cli project --organisation "$org" create fixture --id "$project" >/dev/null
# Let the project start images from a registry.
environments=(environment --organisation "$org" --project "$project")
cli "${environments[@]}" policy | jq '.imageSources = ["registry"]' >"$scratch/policy"
cli "${environments[@]}" set-policy --spec "$scratch/policy" >/dev/null

tool() {
  local path
  path=$(realpath "$(command -v "$1")")
  jq -n --arg p "$path" --arg s "$(sha256sum "$path" | cut -d' ' -f1)" '{path: $p, sha256: $s}'
}
declare -A node=()
worker() { # NAME INDEX
  local name=$1 dir=$scratch/$1 host=$scratch/$1/host
  echo '{"control":false,"host":["container","volume"]}' >"$scratch/roles"
  cli join-token create --name "$name" --endpoint "$net.10:18443" --roles-file "$scratch/roles" | jq -er .joinString >"$dir/offer"
  on "$name" "$daemon" --output json join --name "$name" --state-dir "$dir/state" --offer-file "$dir/offer" >"$dir/joined"
  node[$name]=$(jq -er .nodeId "$dir/joined")
  truncate -s 384M "$dir/cache.ext4"
  mkfs.ext4 -q "$dir/cache.ext4"
  on "$name" mount -o loop,nodev,nosuid "$dir/cache.ext4" "$host/images"
  on "$name" chmod 0700 "$host/images"
  on "$name" mount --bind "$host/mounts" "$host/mounts"
  on "$name" mount --make-private "$host/mounts"
  echo '+cpu +memory +pids' >/sys/fs/cgroup/cgroup.subtree_control
  mkdir "$cgroup-$name"
  cat >"$dir/containerd.toml" <<C
version = 3
root = "$host/images"
state = "$host/engine"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "$host/sockets/containerd.sock"
C
  (
    umask 022
    become "$name" "$scratch/tools/containerd" --config "$dir/containerd.toml" >>"$scratch/$name-containerd.log" 2>&1
  ) &
  pids+=("$!")
  wait_for 60 test -S "$host/sockets/containerd.sock"
  chmod 0600 "$host/sockets/containerd.sock"
  jq -n --arg org "$org" --arg h "$host" --arg v "$version" --arg cg "$cgroup-$name" --arg base "10.8$2.0.0" \
    --argjson ctr "$(tool ctr)" --argjson shim "$(tool containerd-shim-runc-v2)" --argjson runc "$(tool runc)" \
    --argjson ip "$(tool ip)" --argjson nft "$(tool nft)" --argjson nsenter "$(tool nsenter)" \
    --argjson conntrack "$(tool conntrack)" --argjson mkfs "$(tool mke2fs)" '
    {organisation: $org, runtimeRoot: ($h + "/runtime"), networkRoot: ($h + "/network"), registryStaging: ($h + "/staging"),
     imageRoot: ($h + "/images"), containerdSocket: ($h + "/sockets/containerd.sock"), containerdVersion: $v, cgroupParent: $cg,
     cpuMillis: 1000, memoryBytes: 536870912, processLimit: 128, imageCacheBytes: 402653184, imageBytes: 134217728,
     volumeRoot: ($h + "/volumes"), volumeMount: {root: ($h + "/mounts"), mkfs: $mkfs},
     range: {base: $base, prefix: 24, project_prefix: 28},
     ctr: $ctr, shim: $shim, runc: $runc, ip: $ip, nft: $nft, nsenter: $nsenter, conntrack: $conntrack}' >"$dir/executor.json"
  become "$name" env CANAVERAL_HOST_EXECUTOR_QUEUE="$dir/queue" "$daemon" --output json serve --control false --host true \
    --mesh-advertise "198.18.124.1$2:51820" --state-dir "$dir/state" --runtime-dir "$dir/run" >>"$scratch/$name.log" 2>&1 &
  pids+=("$!")
  mesh "$name" "1$2" "${node[$name]}"
  executor "$name"
  local role
  jq -n --arg org "$org" '{kind: "dedicated", organisationId: $org}' >"$scratch/tenancy"
  jq -n '{cpuMillicores: 0, memoryBytes: 0, diskBytes: 0, gpuMemoryBytes: 0} as $zero | {permanent: ($zero +
    {cpuMillicores: 800, memoryBytes: 402653184, diskBytes: 268435456}), ephemeral: $zero, headroom: $zero, failoverReserve: null, volumeBytes: 134217728}' >"$scratch/budgets"
  configure() {
    role=$(cli node show "${node[$name]}" | jq -er .version) &&
      cli node update "${node[$name]}" --version "$role" --tenancy-file "$scratch/tenancy" --budgets-file "$scratch/budgets" >/dev/null
  }
  wait_for 30 configure
}
executor() {
  local dir=$scratch/$1
  become "$1" "$daemon" --output json host-executor --state-dir "$dir/state" --queue "$dir/queue" --config "$dir/executor.json" \
    >>"$scratch/$1-executor.log" 2>&1 &
  pids+=("$!")
}
worker w1 1
worker w2 2
# Containers are placed only where the mesh works.
meshed() { local_status "$1" | jq -e '.mesh.gate == "open"' >/dev/null; }
for name in control w1 w2; do wait_for 60 meshed "$name"; done
say 'two workers joined'

volume=10000000-0000-4000-8000-000000000003
jq -n --arg node "${node[w1]}" '{sizeBytes: 67108864, placement: {kind: "local", nodeId: $node}}' >"$scratch/volume"
volumes=(volume --organisation "$org" --project "$project")
services=(permanent --organisation "$org" --project "$project" service)
cli "${volumes[@]}" create "$volume" --spec "$scratch/volume" >/dev/null
service() { # ID NAME VOLUME SCRIPT
  jq -n --arg name "$2" --arg volume "$3" --arg script "$4" --arg digest "$digest" --arg arch "$arch" '
    {schemaVersion: 1, name: $name, workload: {kind: "service", config: {architecture: $arch, replicas: 1, containers: [{
      name: $name, image: {registry: "mirror.gcr.io", repository: "library/busybox", digest: $digest},
      command: ["/bin/sh", "-c", $script],
      resources: {cpuMillicores: 100, memoryBytes: 33554432, diskBytes: 8388608, gpuMemoryBytes: 0},
      ports: [{name: "http", port: 8080}],
      healthCheck: {port: "http", intervalSeconds: 5, timeoutSeconds: 1, successThreshold: 2, failureThreshold: 3},
      restartPolicy: "always", secrets: [],
      volumes: (if $volume == "" then [] else [{id: $volume, destination: "/data"}] end)}]}}}' >"$scratch/service"
  cli "${services[@]}" create "$1" --spec "$scratch/service" >/dev/null
}
plain='mkdir -p /tmp/w; exec httpd -f -p 8080 -h /tmp/w'
# One line for each second that a writer ran, with the writer's own mark.
# shellcheck disable=SC2016
writer='mark=$(cat /proc/sys/kernel/random/uuid); echo "start $mark" >>/data/log; sync
  httpd -p 8080 -h /data; while :; do echo "$(date +%s) $mark" >>/data/log; sync; sleep 1; done'
id=([writer]=10000000-0000-4000-8000-000000000011 [plain]=10000000-0000-4000-8000-000000000012
  [late]=10000000-0000-4000-8000-000000000013)
shown() { cli "${services[@]}" show "${id[$1]}"; }
ready() {
  shown "$1" | jq -e '.generation as $g | any(.observed[]; .generation == $g and .state == "ready")' >/dev/null
}
service "${id[writer]}" writer "$volume" "$writer"
wait_for 120 ready writer
service "${id[plain]}" plain '' "$plain"
wait_for 120 ready plain
say 'a service with a volume and one without run'

written() { on w1 find "$scratch/w1/host/mounts" -name log -exec cat {} + 2>/dev/null; }
lines() { written | grep -vc start; }
tasks() { # MACHINE
  on "$1" "$scratch/tools/ctr" --address "$scratch/$1/host/sockets/containerd.sock" --namespace "org-${org//-/}" tasks list 2>/dev/null |
    grep -c RUNNING || true
}
newest() { find "$scratch/w2/state/backups" -name '*.canaveral-backup' 2>/dev/null | sort | tail -n 1; }
# The backup that will be restored: whole, on the second worker, and made
# after both services ran.
since=$(date +%s)
copied() {
  local_status control | jq -e --argjson since "$since" '.backup | .problem == null and .lastCopyAt > $since' >/dev/null &&
    [[ -n $(newest) ]]
}
wait_for 150 copied
backup=$(newest)
cp "$backup" "$scratch/backup"
say "backup $(basename "$backup") is on the second worker"

# Everything from here on is not in the backup.
cli org create after --id 10000000-0000-4000-8000-000000000009 --self-owner >/dev/null
service "${id[late]}" late '' "$plain"
wait_for 120 ready late
before=$(shown writer | jq -c '{generation, permit: .observed[0].permitId}')
said=$(lines)
running=$(($(tasks w1) + $(tasks w2)))
[[ $running == 3 ]]
say "one more service runs; the writer is at $before with $said lines"

# Control's machine is gone. A copy of its disk will come back later.
unplug control
lost=$SECONDS
wait_for 5 bash -c "! ping -c1 -W1 $net.10 >/dev/null 2>&1"
stopped() { (($(tasks w1) + $(tasks w2) == 0)); }

machine fresh 10
mkfifo "$scratch/code"
on fresh "$daemon" --output json restore "$scratch/backup" --state-dir "$scratch/fresh/state" \
  <"$scratch/code" >"$scratch/restored" 2>"$scratch/restore.log" &
restoring=$!
exec 7>"$scratch/code"
asked() { request=$(grep -oE 'canaveral-backup-request-[A-Za-z0-9_-]+' "$scratch/restore.log"); }
wait_for 30 asked
"$client" --output json backup unlock --key-file "$scratch/recovery-key" "$request" | jq -er .unlockCode >&7
exec 7>&-
wait "$restoring"
control fresh
restored=$serving
mesh fresh 10 "$first"
at=fresh
wait_for 30 answers fresh
say "restored after $((SECONDS - lost)) s"
cli org list | jq -e '[.items[].name] == ["fixture"]' >/dev/null
[[ $(cli "${services[@]}" list | jq -c '[.items[].spec.name] | sort') == '["plain","writer"]' ]]

# Nothing is called ready on the word of the lost node.
unready() { ! ready writer && ! ready plain; }
unready

# The permits of the lost node end before anything new starts.
wait_for 120 stopped
unready
say "everything the lost node allowed has stopped, $((SECONDS - lost)) s after the loss"
wait_for 240 ready writer
say "the writer is back, $((SECONDS - lost)) s after the loss"
wait_for 120 ready plain
say "the other service is back, $((SECONDS - lost)) s after the loss"
now=$(shown writer | jq -c '{generation, permit: .observed[0].permitId}')
jq -en --argjson a "$before" --argjson b "$now" '$b.permit > $a.permit + 4294967296 and $b.generation > $a.generation' >/dev/null
# Nothing in the volume is lost, not even what was written after the backup,
# and the two writers never ran at the same time.
(($(lines) > said))
written | awk '
  $1 == "start" { if ($2 in seen) exit 1; seen[$2] = ++writers; next }
  !($2 in seen) || seen[$2] != writers || $1 < last { exit 1 }
  { last = $1 }
  END { exit writers != 2 }'
[[ $(($(tasks w1) + $(tasks w2))) == 2 ]]
echo 'ASSERT RESTORED_CONTROL_TAKES_OVER_SERVICES_AND_VOLUME'

# A service made after the backup is gone. Its host takes it again.
service "${id[late]}" late '' "$plain"
wait_for 120 ready late
echo 'ASSERT RESTORED_CONTROL_STARTS_NEW_WORK'

# The lost machine comes back at another address, with its old disk.
machine moved 13
cp -a "$scratch/control/state/." "$scratch/moved/state/"
rm -rf "$scratch/moved/state/runtime"
ends() { ! kill -0 "$1" 2>/dev/null; }
control moved
moved=$serving
wait_for 30 ends "$moved"
grep -q 'took the place of this one' "$scratch/moved.log"
echo 'ASSERT LOST_CONTROL_STOPS_AT_ANOTHER_ADDRESS'

# The first one never stopped. It gets its network back while the restored
# one is off, so the workers find it.
old=${pids[0]}
kill -0 "$old"
[[ ! -e $scratch/control/state/superseded.json ]]
unplug fresh
plug control
wait_for 90 ends "$old"
grep -q 'took the place of this one' "$scratch/control.log"
unplug control
plug fresh
echo 'ASSERT LOST_CONTROL_STOPS_AT_THE_SHARED_ADDRESS'
sleep 20 # longer than two polls of a worker
kill -0 "$restored"
for name in writer plain late; do wait_for 120 ready "$name"; done
written | awk '$1 == "start" { writers++ } END { exit writers < 2 }'
[[ $(($(tasks w1) + $(tasks w2))) == 3 ]]
say 'the restored cluster runs all three services'
echo 'ASSERT RESTORED_CONTROL_STAYS'
