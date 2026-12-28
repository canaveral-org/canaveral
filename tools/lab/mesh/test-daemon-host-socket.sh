#!/usr/bin/env bash
# Two enrolled daemons whose WireGuard sockets stay on their hosts. Neither
# host forwards, translates or has a route for the mesh, and each mesh
# namespace holds only its tunnel. The member and its worker run under an
# account without root, and both nodes find their own address. The member's
# host sets its network up with one command, and removes it with another.
set -Eeuo pipefail

[[ $# == 1 && -x $1 ]]
if [[ $EUID != 0 ]]; then
  exec sudo -n bash "$0" "$1"
fi
daemon=$1
client="$(dirname "$daemon")/canaveral"
[[ -x $client ]]
umask 077
scratch=$(mktemp -d)
host_a="cvl-hs-host-a-$$" host_b="cvl-hs-host-b-$$"
mesh_a="cvl-hs-mesh-a-$$" mesh_b="cvl-hs-mesh-b-$$"
# The setup command takes an account's name, and every distribution has this one.
account_name=nobody account=$(id -u nobody)
pids=()
cleanup() {
  local result=$?
  for pid in "${pids[@]}"; do kill -KILL "$pid" 2>/dev/null || true; done
  for pid in "${pids[@]}"; do wait "$pid" 2>/dev/null || true; done
  if ((result != 0)); then
    for log in "$scratch"/*.log; do
      [[ -f $log ]] || continue
      printf '%s\n' "${log##*/}" >&2
      grep -v '"level":"INFO"' "$log" | tail -n 15 >&2 || true
    done
  fi
  for ns in "$host_a" "$host_b" "$mesh_a" "$mesh_b"; do ip netns del "$ns" 2>/dev/null || true; done
  for pins in "$scratch"/pins-* "$scratch"/network-b/bpf; do umount "$pins" 2>/dev/null || true; done
  rm -rf "$scratch"
  exit "$result"
}
trap cleanup EXIT
trap 'printf "Failed at line %d: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR

wait_for() {
  local limit=$((SECONDS + $1))
  shift
  until "$@"; do
    if ((SECONDS >= limit)); then
      printf 'Timed out: %s\n' "$*" >&2
      return 1
    fi
    sleep .2
  done
}

chmod 0755 "$scratch"
control_dir="$scratch/a" member_dir="$scratch/b"
mkdir -p "$control_dir/runtime" "$control_dir/adapter" "$member_dir/runtime"
mkdir "$scratch/pins-a"
mount -t bpf -o mode=0700 bpf "$scratch/pins-a"
printf 'Daemon mesh fixture operator password\n' >"$scratch/password"
for ns in "$host_a" "$host_b" "$mesh_a"; do
  ip netns add "$ns"
  ip -n "$ns" link set lo up
  ip netns exec "$ns" sysctl -qw net.ipv4.ip_forward=0 net.ipv6.conf.all.forwarding=0
done
ip -n "$host_a" link add lan0 type veth peer name lan0 netns "$host_b"
ip -n "$host_a" addr add 192.0.2.1/24 dev lan0
ip -n "$host_b" addr add 192.0.2.2/24 dev lan0
ip -n "$host_a" link set lan0 up
ip -n "$host_b" link set lan0 up

# Runs a command as the member's account, with extra rights when named.
as_member() {
  local rights=$1
  shift
  local -a capabilities=(--bounding-set=-all --inh-caps=-all)
  if [[ -n $rights ]]; then
    capabilities=("--bounding-set=-all,$rights" "--inh-caps=-all,$rights" "--ambient-caps=-all,$rights")
  fi
  exec env -i "PATH=$PATH" HOME=/nonexistent setpriv --reuid "$account" --regid "$account" --clear-groups --no-new-privs "${capabilities[@]}" "$@"
}

ip netns exec "$host_a" "$daemon" --output json serve --state-dir "$control_dir" --runtime-dir "$control_dir/runtime" \
  --bind 127.0.0.1:0 --replication-bind 127.0.0.1:27131 --enrolment-bind 192.0.2.1:0 \
  --mesh-advertise auto >"$scratch/control.log" 2>&1 &
control_pid=$!
pids+=("$control_pid")
log_address() {
  jq -Rrj --arg name "$1" 'fromjson? | select(.fields.message == $name) | .fields.address' "$scratch/control.log"
}
control_listening() {
  api=$(log_address 'control role listening')
  enrolment=$(log_address 'node enrolment listening')
  [[ -n $api && -n $enrolment && -f $control_dir/operator-setup.token ]]
}
wait_for 30 control_listening
cli() {
  ip netns exec "$host_a" "$client" --output json --api "http://$api" --session-file "$scratch/session.json" "$@"
}
cli setup --credential-file "$control_dir/operator-setup.token" --password-file "$scratch/password" \
  --recovery-key-file "$scratch/recovery-key.txt" --display-name "Fixture operator" >"$scratch/account"
cli login "$(jq -er .id "$scratch/account")" --password-file "$scratch/password" >/dev/null
control_node=$(cli node list | jq -er '.items[0].id')
printf '{"control":false,"host":["vm"]}\n' >"$scratch/roles"
cli join-token create --endpoint "$enrolment" --roles-file "$scratch/roles" | jq -er .joinString >"$member_dir/offer"
chown -R "$account:$account" "$member_dir"
ip netns exec "$host_b" "$BASH" -c "$(declare -f as_member); account=$account; as_member '' \"\$@\"" _ \
  "$daemon" --output json join --state-dir "$member_dir" --offer-file "$member_dir/offer" >"$scratch/member"
installation=$(jq -er .installationId "$scratch/member")
member_node=$(jq -er .nodeId "$scratch/member")

prepare_link() {
  ip netns exec "$1" "$daemon" --output json mesh-link prepare --namespace "/run/netns/$2" \
    --installation "$installation" --node "$3"
}
[[ $(prepare_link "$host_a" "$mesh_a" "$control_node" | jq .created) == true ]]
[[ $(prepare_link "$host_a" "$mesh_a" "$control_node" | jq .created) == false ]]

# Enters only the host's network, so that what it mounts stays after it ends.
member_network() {
  nsenter --net="/run/netns/${from:-$host_b}" -- "$daemon" --output json host-network "$1" --namespace "/run/netns/$mesh_b" \
    --runtime-dir "$scratch/network-b" --state-dir "$member_dir" --daemon-account "$account_name"
}
no_member_network() {
  [[ ! -e /run/netns/$mesh_b && ! -e $scratch/network-b/bpf ]] && (($(sockets "$host_b") == 0))
}
sockets() {
  ip netns exec "$1" ss -H -uln 'sport = :51820' | wc -l
}
[[ $(member_network check | jq .ready) == true ]]
ip -n "$host_b" addr add 10.130.4.1/24 dev lan0
if member_network prepare >"$scratch/refusal" 2>&1; then
  echo 'A machine inside the project range was accepted' >&2
  exit 1
fi
grep -q '10.130.4.0/24 on lan0 overlaps 10.128.0.0/12' "$scratch/refusal"
no_member_network
ip -n "$host_b" addr del 10.130.4.1/24 dev lan0
: >"/run/netns/$mesh_b" # as an interrupted setup or removal leaves it
[[ $(member_network close | jq .closed) == false ]]
[[ $(member_network remove | jq .removed) == false ]]
no_member_network
: >"/run/netns/$mesh_b"
# Of two setups at once, one creates the namespace and both succeed.
member_network prepare >"$scratch/first" & first=$!
member_network prepare >"$scratch/second"
wait "$first"
[[ $(jq -s 'map(.created) | sort' -c "$scratch/first" "$scratch/second") == '[false,true]' ]]
# `ip netns` made the other one, which can show up in more than one place.
[[ $(grep -c " /run/netns/$mesh_b " /proc/self/mounts) == $(grep -c " /run/netns/$mesh_a " /proc/self/mounts) ]]
[[ $(member_network prepare | jq .created) == false ]]
[[ $(member_network check | jq .ready) == true ]]
[[ $(ip netns exec "$mesh_b" cat /proc/sys/net/ipv4/ip_forward /proc/sys/net/ipv4/conf/all/rp_filter | paste -sd' ') == '1 0' ]]
[[ $(ip netns exec "$host_b" cat /proc/sys/net/ipv4/ip_forward) == 0 ]]
[[ $(stat -c '%u %a' "$scratch/network-b/bpf") == "$account 1700" ]] # sticky by kernel
echo 'ASSERT DAEMON_MESH_HOST_NETWORK_PREPARED'

ip netns exec "$mesh_a" "$daemon" --output json mesh-worker --host-socket --socket "$control_dir/runtime/mesh.sock" \
  --bpffs "$scratch/pins-a" --adapter-runtime "$control_dir/adapter" >"$scratch/control-worker.log" 2>&1 &
pids+=("$!")
start_member_worker() {
  ip netns exec "$mesh_b" "$BASH" -c "$(declare -f as_member); account=$account; as_member +net_admin,+bpf \"\$@\"" _ \
    "$daemon" --output json mesh-worker --host-socket --socket "$member_dir/runtime/mesh.sock" \
    --bpffs "$scratch/network-b/bpf" --adapter-runtime "$member_dir/adapter" >>"$scratch/member-worker.log" 2>&1 &
  worker_pid=$!
  pids+=("$worker_pid")
}
start_member_worker
ip netns exec "$host_b" "$BASH" -c "$(declare -f as_member); account=$account; as_member '' \"\$@\"" _ \
  "$daemon" --output json serve --control false --state-dir "$member_dir" --runtime-dir "$member_dir/runtime" \
  --mesh-advertise auto >"$scratch/member.log" 2>&1 &
member_pid=$!
pids+=("$member_pid")

status() {
  "$daemon" --output json status --local --state-dir "$1" --runtime-dir "$1/runtime"
}
member_status() {
  (as_member '' "$daemon" --output json status --local --state-dir "$member_dir" --runtime-dir "$member_dir/runtime")
}
open_path() {
  jq -er --arg peer "$1" 'select(.daemonRunning and .mesh.gate == "open") | .mesh.peers[] |
    select(.nodeId == $peer and .directPathVerified) | .overlayAddress'
}
both_paths() {
  a_overlay=$(member_status | open_path "$control_node") && b_overlay=$(status "$control_dir" | open_path "$member_node")
}
ping_peer() {
  ip netns exec "$1" ping -6 -n -c1 -W1 -w1 "$2" >/dev/null
}
traffic() {
  both_paths && ping_peer "$mesh_a" "$b_overlay" && ping_peer "$mesh_b" "$a_overlay"
}
wait_for 60 traffic
for host in "$host_a" "$host_b"; do
  (($(sockets "$host") > 0))
  [[ -z $(ip -n "$host" -4 route show proto 99) ]]
done
for mesh in "$mesh_a" "$mesh_b"; do
  (($(sockets "$mesh") == 0))
  [[ -z $(ip -n "$mesh" -4 route show) ]]
done
echo 'ASSERT DAEMON_MESH_HOST_SOCKET_TRAFFIC'

# The member's address changes under it, as after a new DHCP lease.
ip -n "$host_b" addr del 192.0.2.2/24 dev lan0
ip -n "$host_b" addr add 192.0.2.77/24 dev lan0
told_new_address() {
  status "$control_dir" | jq -e --arg peer "$member_node" \
    'any(.mesh.peers[]; .nodeId == $peer and .endpoint == "192.0.2.77:51820")' >/dev/null
}
wait_for 40 told_new_address
wait_for 60 traffic
grep -q mesh_address_changed "$scratch/member.log"
echo 'ASSERT DAEMON_MESH_HOST_SOCKET_ADDRESS_CHANGE'

kill -STOP "$control_pid"
expired() {
  member_status | jq -e '.mesh.gate == "expired"' >/dev/null
}
wait_for 35 expired
if ping_peer "$mesh_b" "$a_overlay"; then
  echo 'An expired grant passed overlay traffic' >&2
  exit 1
fi
kill -CONT "$control_pid"
wait_for 60 traffic
echo 'ASSERT DAEMON_MESH_HOST_SOCKET_EXPIRY'

# Removal leaves nothing on the host, like a reboot. Setup starts over.
kill -KILL "$worker_pid"
wait "$worker_pid" 2>/dev/null || true
# Without the node's identity it changes nothing, rather than leave the link.
mv "$member_dir/node-enrolment.json" "$scratch/identity"
if member_network remove >"$scratch/refusal" 2>&1; then
  echo 'Removal left the link behind and reported success' >&2
  exit 1
fi
[[ $(stat -f -c %T "$scratch/network-b/bpf") == bpf_fs ]] && (($(sockets "$host_b") > 0))
mv "$scratch/identity" "$member_dir/node-enrolment.json"
[[ $(member_network remove | jq .removed) == true ]]
no_member_network
[[ $(member_network remove | jq .removed) == false ]]
[[ $(member_network prepare | jq .created) == true ]]
start_member_worker
wait_for 60 traffic
echo 'ASSERT DAEMON_MESH_HOST_SOCKET_RESTART'

# Root replaces the link while the worker keeps running.
ip -n "$mesh_b" link del cnvwg0
[[ $(member_network prepare | jq .created) == false ]]
wait_for 60 traffic
kill -0 "$worker_pid"
grep -q mesh_link_replaced "$scratch/member-worker.log"
echo 'ASSERT DAEMON_MESH_HOST_SOCKET_REPLACED_LINK'

# A killed worker cannot drop a packet that waits for a handshake, and the
# packet would leave after the grant has ended. What systemd runs after the
# worker takes the link down. Count data packets where they arrive.
ip netns exec "$host_a" nft -f - <<'EOF'
table inet late {
  counter data { }
  chain input {
    type filter hook input priority 0
    udp dport 51820 @th,64,8 4 udp length > 40 counter name data
  }
}
EOF
data_packets() {
  ip netns exec "$host_a" nft -j list counter inet late data | jq '.nftables[] | .counter? // empty | .packets'
}
# The report is up to half a second old and can still speak of the link before.
# This one has its peer and its socket only once the worker opened it.
opened_anew() {
  [[ -n $(ip netns exec "$mesh_b" wg show cnvwg0 peers) ]] && (($(sockets "$host_b") > 0)) &&
    member_status | jq -e '.mesh.gate == "open"' >/dev/null
}
late_packets() {
  wait_for 60 traffic
  ip netns exec "$host_b" nft 'table inet cable { chain output { type filter hook output priority 0; udp dport 51820 drop; }; }'
  # Two handshakes that start at the same moment cancel each other, and both
  # sides then try again in step. Only this node may start one here.
  ip netns exec "$host_b" nft 'table inet quiet { chain input { type filter hook input priority 0; udp dport 51820 @th,64,8 1 drop; }; }'
  # A new link has no session, so WireGuard holds the packet.
  ip -n "$mesh_b" link del cnvwg0
  member_network prepare >/dev/null
  wait_for 30 opened_anew
  kill -KILL "$worker_pid"
  wait "$worker_pid" 2>/dev/null || true
  # The grant outlives the worker, and nothing can drop this packet now.
  if ping_peer "$mesh_b" "$a_overlay"; then
    return 1
  fi
  "$@"
  # Only this node loses its grant. The other one stays up and can answer.
  kill -STOP "$member_pid"
  sleep 25 # longer than any grant
  before=$(data_packets)
  ip netns exec "$host_b" nft delete table inet cable
  sleep 12 # WireGuard tries a handshake every five seconds.
  late=$(($(data_packets) - before))
  ip netns exec "$host_b" nft delete table inet quiet
  kill -CONT "$member_pid"
  start_member_worker
}
after_worker() {
  (($(sockets "$host_b") > 0))
  # systemd runs this inside the mesh namespace.
  [[ $(from=$mesh_b member_network close | jq .closed) == true ]]
  (($(sockets "$host_b") == 0))
}
late_packets true
((late > 0))
late_packets after_worker
((late == 0))
wait_for 60 traffic
echo 'ASSERT DAEMON_MESH_HOST_NETWORK_CLOSED'
