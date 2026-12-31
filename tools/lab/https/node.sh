#!/usr/bin/env bash
# One worker machine of test-host-loss.sh, from power on to power cut. It is
# process 1 of its own process and mount namespace and runs in the network
# namespace of its machine. When it is killed, everything on the machine ends
# at once. Only the disk stays: the directory below. Usage: node.sh INDEX
# test-host-loss.sh exports what this file uses.
# shellcheck disable=SC2154
set -Eeuo pipefail
umask 077
ulimit -Hn 65536
ulimit -Sn 1024
index=$1
disk=$scratch/host$index run=$scratch/host$index/run
in_ns() {
  local ns=$1; shift
  nsenter --net="/run/netns/$ns" -- "$@"
}

# What a real machine loses with its power.
for directory in /run/netns /run/canaveral-mesh /run/canaveral-executor /run/containerd "$run"; do
  mount -t tmpfs -o mode=0700 tmpfs "$directory"
done
mkdir "$run"/{runtime,guard,containerd,state,bpffs,adapter}
cat /proc/sys/kernel/random/uuid >"$run/boot_id"
chmod 0444 "$run/boot_id"
mount --bind "$run/boot_id" /proc/sys/kernel/random/boot_id
mount -t bpf -o mode=0700 bpf "$run/bpffs"
mount -o loop,nodev,nosuid "$disk/images.ext4" "$disk/images"

read -ra peers <<<"$node_peers"
bash "$here/../mesh/provision-linux.sh" prepare --acknowledge-host-forwarding --namespace mesh --host-link meshhost \
  --installation "$installation" --node "$node" --endpoint "198.18.124.1$index" --gateway 169.254.241.1 "${peers[@]}" >/dev/null

# The service manager of the machine: start again after three seconds.
keep() {
  local log=$scratch/host$index-$1.log
  shift
  while :; do
    "$@" >>"$log" 2>&1 || true
    sleep 3
  done
}
export CANAVERAL_HOST_EXECUTOR_QUEUE=$disk/queue
(
  umask 022
  export PATH="$tools/bin:$PATH"
  keep containerd "$tools/bin/containerd" --config "$disk/containerd.toml"
) &
until "$tools/bin/ctr" --address "$run/containerd/containerd.sock" --timeout 1s version >/dev/null 2>&1; do sleep .2; done
chmod 0600 "$run/containerd/containerd.sock"
keep serve "$daemon" --output json serve --control false --host true --state-dir "$disk/state" --runtime-dir "$run/runtime" \
  --mesh-advertise "198.18.124.1$index:51820" &
keep mesh in_ns mesh "$daemon" --output json mesh-worker --socket "$run/runtime/mesh.sock" --bpffs "$run/bpffs" \
  --adapter-runtime "$run/adapter" --project-guard "$run/guard/project.json" --inside g-in --outside g-out --underlay mesh-lan &
until [[ -f $disk/state/node-enrolment.json ]]; do sleep .2; done
keep executor "$daemon" --output json host-executor --state-dir "$disk/state" --queue "$disk/queue" --config "$disk/executor.json" &
wait
