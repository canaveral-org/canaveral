# shellcheck shell=sh
# A cluster of one control node on the computer that runs the lab. Source after
# lib.sh. It needs CANAVERAL_OS_DAEMON and CANAVERAL_OS_CLI, both from the same
# version of the core. Machines with QEMU's user network reach it at 10.0.2.2.
# For the network of machine.sh, set cluster_address to 192.0.2.1. Machines only
# run work when they reach the control node over the mesh. Set cluster_mesh=yes
# for that. It needs root, and one cluster at a time on this computer.
# shellcheck disable=SC2154 # work comes from lib.sh

cluster=$work/cluster
cluster_api=127.0.0.1:18080

cluster_start() {
  rm -rf "$cluster"
  (
    umask 077
    mkdir -p "$cluster/state" "$cluster/run"
    echo '{}' >"$cluster/config.json"
    head -c 24 /dev/urandom | base64 >"$cluster/password"
  )
  set --
  [ "${cluster_mesh:-no}" = no ] || set -- env CANAVERAL_CORE_MESH_SOCKET="$cluster/mesh/mesh.sock" \
    CANAVERAL_CORE_MESH_ADVERTISE="${cluster_address:-10.0.2.2}:51820"
  "$@" "$CANAVERAL_OS_DAEMON" serve --config "$cluster/config.json" --state-dir "$cluster/state" \
    --runtime-dir "$cluster/run" --control true --host false --bind "$cluster_api" \
    --replication-bind 127.0.0.1:17101 --enrolment-bind "${cluster_address:-127.0.0.1}:17444" \
    --enrolment-advertise "${cluster_address:-10.0.2.2}:17444" >"$cluster/log" 2>&1 &
  echo $! >"$cluster/pid"
  for _ in $(seq 60); do
    [ ! -s "$cluster/state/operator-setup.token" ] || break
    kill -0 "$(cat "$cluster/pid")" 2>/dev/null || break
    sleep 1
  done
  cluster_operator=$(cluster_cli setup --credential-file "$cluster/state/operator-setup.token" \
    --password-file "$cluster/password" --display-name "Lab operator" | jq -r .id) &&
    [ -n "$cluster_operator" ] &&
    cluster_cli login "$cluster_operator" --password-file "$cluster/password" >/dev/null ||
    {
      tail -n 30 "$cluster/log" >&2; return 1
    }
  [ "${cluster_mesh:-no}" = no ] || cluster_mesh_start
}
# The two services that the installer makes for the mesh of a control node.
cluster_mesh_start() {
  "$CANAVERAL_OS_DAEMON" host-network prepare --state-dir "$cluster/state" --daemon-account root >/dev/null || return 1
  mkdir -m 700 "$cluster/mesh"
  ip netns exec canaveral "$CANAVERAL_OS_DAEMON" mesh-worker --host-socket --socket "$cluster/mesh/mesh.sock" \
    --bpffs /run/canaveral-network/bpf --adapter-runtime "$cluster/state/mesh-adapter" \
    --project-guard "$cluster/mesh/project-guard.json" >"$cluster/mesh/log" 2>&1 &
  echo $! >"$cluster/mesh/pid"
}
cluster_stop() {
  # A trial can stop while the control node is paused.
  if [ -f "$cluster/pid" ]; then kill "$(cat "$cluster/pid")" 2>/dev/null && kill -CONT "$(cat "$cluster/pid")" 2>/dev/null || true; fi
  rm -f "$cluster/pid"
  [ -f "$cluster/mesh/pid" ] || return 0
  kill "$(cat "$cluster/mesh/pid")" 2>/dev/null || true
  rm -f "$cluster/mesh/pid"
  sleep 1
  "$CANAVERAL_OS_DAEMON" host-network remove --state-dir "$cluster/state" --daemon-account root >/dev/null || true
}
# The setup writes a recovery key into the current directory.
cluster_cli() {
  (cd "$cluster" && "$CANAVERAL_OS_CLI" --output json --api "http://$cluster_api" --session-file "$cluster/session.json" "$@")
}
# The state of the node called NAME, or nothing.
cluster_node() { cluster_cli node list | jq -r --arg name "$1" '.items[] | select(.name == $name) | .cluster.state'; }
