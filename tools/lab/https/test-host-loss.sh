#!/usr/bin/env bash
# An app from a stack file answers on a public HTTPS hostname while one of
# its machines loses power, and then the machine that visitors try first.
# One control node and three workers, each in its own namespaces, share one
# network with the outside world of test-linux.sh.
# Usage: test-host-loss.sh CANAVERALD (built with the feature
# lab-acme-authority, with canaveral beside it)
set -Eeuo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $# == 1 && -x $1 && -x $(dirname "$1")/canaveral ]] || {
  echo 'usage: test-host-loss.sh CANAVERALD' >&2; exit 2
}
if [[ $EUID != 0 ]]; then exec sudo -n --preserve-env=CNV_HTTPS_RUNTIME,CNV_HTTPS_LOG_LINES,CNV_LOSS_SECONDS bash "$0" "$1"; fi
# Clean-up kills every process it can see, so go on only as process 1.
if [[ ${CNV_HTTPS_INSIDE:-} != 1 || $$ != 1 ]]; then
  export CNV_HTTPS_INSIDE=1
  exec unshare --mount --pid --fork --kill-child --mount-proc --propagation private bash "$0" "$(realpath "$1")"
fi

daemon=$1
client="$(dirname "$daemon")/canaveral"
# shellcheck source=tools/lab/https/common.sh
source "$here/common.sh"
hosts=(1 2 3)
control=192.0.2.10
address() { printf '192.0.2.1%s' "$1"; }
addresses=$(address 1),$(address 2),$(address 3)

# ---- the network ---------------------------------------------------------------

ip netns add outside
ip -n outside link set lo up
ip -n outside link add street type bridge
ip -n outside addr add "$outside/24" dev street
ip -n outside addr add "$registry/32" dev lo
ip -n outside link set street up
# A machine that is not switched on yet: one cable to the street.
plug_in() { # NAMESPACE ADDRESS
  ip netns add "$1"
  ip -n "$1" link set lo up
  ip -n "$1" link add public type veth peer name "to-$1" netns outside
  ip -n outside link set "to-$1" master street up
  ip -n "$1" addr add "$2/24" dev public
  ip -n "$1" link set public up
  ip -n "$1" route add "$registry/32" via "$outside"
  in_ns "$1" sysctl -qw net.ipv4.ip_forward=1
}
plug_in control "$control"
for i in "${hosts[@]}"; do plug_in "host$i" "$(address "$i")"; done
in_ns outside node "$here/outside.mjs" "$world" "$outside" "$registry" 3600 >"$scratch/outside.log" 2>&1 &
wait_for 'the outside world' 10 grep -q '"event":"ready"' "$scratch/outside.log"
visit() { in_ns outside node "$here/client.mjs" "$1" "$world/ca.pem" "$2" www.example.com "${@:3}"; }
events() { jq -c --arg event "$1" 'select(.event == $event)' "$scratch/outside.log" | wc -l; }

# ---- the control node ------------------------------------------------------------

state=$scratch/control runtime=$scratch/control/runtime
mkdir -p "$runtime" "$scratch/bpffs" "$scratch/adapter"
printf 'HTTPS fixture operator password\n' >"$scratch/password"
head -c 32 /dev/urandom >"$scratch/wrapping.key"
nsenter --net=/run/netns/control -- "$daemon" --output json serve --state-dir "$state" --runtime-dir "$runtime" \
  --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444 --enrolment-bind "$control:18443" --mesh-advertise 198.18.124.10:51820 \
  --control true --host false --ordinary-renewal true \
  --acme-directory https://authority.example.com:14000/directory --acme-accept-terms true \
  --acme-wrapping-key-file "$scratch/wrapping.key" >"$scratch/control.log" 2>&1 &
serve=$!
cli() { in_ns control "$client" --output json --api http://127.0.0.1:18080 --session-file "$scratch/session.json" "$@"; }
wait_for 'the setup credential' 60 test -f "$state/operator-setup.token"
setup() {
  cli setup --credential-file "$state/operator-setup.token" --password-file "$scratch/password" \
    --recovery-key-file "$scratch/recovery-key.txt" --display-name 'Fixture operator' >"$scratch/account"
}
wait_for 'operator setup' 30 setup
cli login "$(jq -er .id "$scratch/account")" --password-file "$scratch/password" >/dev/null
control_node=$(cli node list | jq -er '.items[0].id')
org=$(uuid) project=$(uuid)
cli org create https-lab --id "$org" --self-owner >/dev/null
cli project --organisation "$org" create web --id "$project" >/dev/null
api="http://127.0.0.1:18080/api/v1/organisations/$org/projects/$project"
request() {
  in_ns control curl --fail --silent --show-error --max-time 30 \
    --config <(jq -r '"header = \"Authorization: Bearer " + .token + "\""' "$scratch/session.json") "$@"
}
request "$api/ephemeral-policy" | jq '.imageSources = ["registry"]' >"$scratch/policy.json"
request -X PUT -H 'Content-Type: application/json' -H "Operation-Id: $(uuid)" --data-binary @"$scratch/policy.json" "$api/ephemeral-policy" >/dev/null

# ---- three workers ----------------------------------------------------------------

for controller in cpu memory pids; do
  grep -qw "$controller" /sys/fs/cgroup/cgroup.subtree_control || fail "the root cgroup does not delegate $controller"
done
tool() {
  local path
  path=$(readlink -f -- "$1")
  jq -cn --arg path "$path" --arg sha "$(sha256sum "$path" | cut -d' ' -f1)" '{path:$path,sha256:$sha}'
}
jq -n --argjson ctr "$(tool "$tools/bin/ctr")" --argjson shim "$(tool "$tools/bin/containerd-shim-runc-v2")" \
  --argjson runc "$(tool "$tools/bin/runc")" --argjson ip "$(tool "$(command -v ip)")" --argjson nft "$(tool "$(command -v nft)")" \
  --argjson nsenter "$(tool "$(command -v nsenter)")" --argjson conntrack "$(tool "$(command -v conntrack)")" \
  '{ctr:$ctr,shim:$shim,runc:$runc,ip:$ip,nft:$nft,nsenter:$nsenter,conntrack:$conntrack}' >"$scratch/tools.json"
printf '{"control":false,"host":["container","ingress"]}\n' >"$scratch/roles.json"
jq -n --arg org "$org" '{kind:"dedicated",organisationId:$org}' >"$scratch/tenancy.json"
jq -n '{cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
  {permanent:($zero + {cpuMillicores:1000,memoryBytes:1073741824,diskBytes:536870912}),
   ephemeral:$zero,headroom:$zero,failoverReserve:null}' >"$scratch/budgets.json"

nodes=() installation=
for i in "${hosts[@]}"; do
  disk=$scratch/host$i
  mkdir -p "$disk"/{state,queue,images,run}
  truncate -s 512M "$disk/images.ext4"
  mkfs.ext4 -q -E root_owner=0:0 "$disk/images.ext4"
  cat >"$disk/containerd.toml" <<TOML
version = 3
root = "$disk/images"
state = "$disk/run/state"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "$disk/run/containerd/containerd.sock"
TOML
  jq --arg org "$org" --arg disk "$disk" --arg version "$(pin containerd .version)" --arg cgroup "$cgroup-$i" --arg base "10.8$i.0.0" '. +
    {organisation:$org,runtimeRoot:($disk+"/runtime"),networkRoot:($disk+"/network"),registryStaging:($disk+"/registry-staging"),
     imageRoot:($disk+"/images"),containerdSocket:($disk+"/run/containerd/containerd.sock"),containerdVersion:$version,
     cgroupParent:$cgroup,cpuMillis:1000,memoryBytes:536870912,processLimit:256,imageCacheBytes:536870912,imageBytes:134217728,
     range:{base:$base,prefix:24,project_prefix:28},ingress:true,
     routedNetwork:{namespace:"/run/netns/mesh",interface:"cnvwg0",meshRuntime:($disk+"/run/runtime"),projectGuard:($disk+"/run/guard/project.json")}}' \
    "$scratch/tools.json" >"$disk/executor.json"
  cli join-token create --endpoint "$control:18443" --roles-file "$scratch/roles.json" | jq -er .joinString >"$disk/offer"
  in_ns "host$i" "$daemon" --output json join --state-dir "$disk/state" --offer-file "$disk/offer" >"$disk/member"
  nodes[i]=$(jq -er .nodeId "$disk/member")
  installation=$(jq -er .installationId "$disk/member")
done

peer=(--peer "198.18.124.10=$control")
for i in "${hosts[@]}"; do peer[i * 2]=--peer peer[i * 2 + 1]="198.18.124.1$i=$(address "$i")"; done
in_ns control bash "$here/../mesh/provision-linux.sh" prepare --acknowledge-host-forwarding --namespace mesh --host-link meshhost \
  --installation "$installation" --node "$control_node" --endpoint 198.18.124.10 --gateway 169.254.241.1 "${peer[@]:2}" >/dev/null
mount -t bpf -o mode=0700 bpf "$scratch/bpffs"
in_ns mesh "$daemon" --output json mesh-worker --socket "$runtime/mesh.sock" --bpffs "$scratch/bpffs" --adapter-runtime "$scratch/adapter" \
  --inside g-in --outside g-out --underlay mesh-lan >"$scratch/control-mesh.log" 2>&1 &

machines=()
export here daemon scratch tools installation
power_on() { # INDEX
  local i=$1 j others=(--peer "198.18.124.10=$control")
  for j in "${hosts[@]}"; do if ((j != i)); then others+=(--peer "198.18.124.1$j=$(address "$j")"); fi; done
  mkdir "$cgroup-$i"
  node=${nodes[i]} node_peers="${others[*]}" nsenter --net="/run/netns/host$i" -- \
    unshare --mount --pid --fork --kill-child --mount-proc --propagation private bash "$here/node.sh" "$i" >"$scratch/host$i.log" 2>&1 &
  machines[i]=$!
}
# The cable goes first, so the machine says no goodbye: visitors and control
# hear nothing, not even that a connection ended.
power_cut() { # INDEX
  local i=$1
  ip -n outside link set "to-host$i" down
  kill -KILL "${machines[i]}"
  wait "${machines[i]}" 2>/dev/null || true
  ip netns del "host$i"
}
empty_cgroup() { find "$cgroup-$1" -depth -type d -exec rmdir {} +; }
return_power() { # INDEX
  wait_for "the processes of host $1 to end" 30 empty_cgroup "$1"
  plug_in "host$1" "$(address "$1")"
  power_on "$1"
}
for i in "${hosts[@]}"; do power_on "$i"; done

operator() { cli ingress operator "$@" >/dev/null; }
for i in "${hosts[@]}"; do
  id=${nodes[i]}
  update_node() {
    cli node update "$id" --version "$(cli node show "$id" | jq -er .version)" --roles-file "$scratch/roles.json" \
      --tenancy-file "$scratch/tenancy.json" --budgets-file "$scratch/budgets.json" >/dev/null
  }
  wait_for "the settings of host $i" 90 update_node
  operator set-addresses "$id" --address "$(address "$i")"
  operator set-shared-web-listeners "$id" --address "$(address "$i")" --port 80 --port 443
done
# A worker takes containers once its mesh is open and control has seen that,
# which control renews every few seconds. Control must also know that it can run
# them. A worker says so when it starts and then every 15 seconds, and its first
# report can go out before its executor is up. All three share the app from the
# start.
on_host() { # INDEX COMMAND...: a command among the mounts of that machine
  local i=$1
  shift
  nsenter --target "$(pgrep -P "${machines[i]}" | head -n1)" --mount -- "$@"
}
gate_open() {
  on_host "$1" "$daemon" --output json status --local --state-dir "$scratch/host$1/state" --runtime-dir "$scratch/host$1/run/runtime" |
    jq -e '.daemonRunning and .mesh.gate == "open"' >/dev/null
}
for i in "${hosts[@]}"; do wait_for "the mesh gate of host $i" 90 gate_open "$i"; done
sleep 5
takes_containers() { cli node show "$1" | jq -e '.inventory.features // [] | index("service_image")' >/dev/null; }
for i in "${hosts[@]}"; do wait_for "control to know what host $i can run" 60 takes_containers "${nodes[i]}"; done
say three_workers_joined

# ---- an app from a stack file --------------------------------------------------------

cat >"$scratch/stack.yaml" <<YAML
stack: shop
services:
  web:
    architecture: $arch
    replicas: 3
    containers:
      web:
        image: $image_ref
        cpu: 0.1
        memory: 64MiB
        disk: 16MiB
        ports: { http: 8080 }
        health: { port: http, interval: 5s, timeout: 1s, successes: 1, failures: 2 }
  api:
    architecture: $arch
    replicas: 2
    containers:
      api:
        image: $image_ref
        cpu: 0.1
        memory: 64MiB
        disk: 16MiB
        ports: { http: 8080 }
        health: { port: http, interval: 5s, timeout: 1s, successes: 1, failures: 2 }
routes:
  site: { https: www.example.com, to: web/http, audience: public }
YAML
cli stack --organisation "$org" --project "$project" apply "$scratch/stack.yaml" --yes >"$scratch/applied.json"
permanent() { cli permanent --organisation "$org" --project "$project" "$@"; }
web=$(permanent service list | jq -er '.items[] | select(.spec.name == "web" or .name == "web") | .id')
backend=$(permanent service list | jq -er '.items[] | select(.spec.name == "api" or .name == "api") | .id')
route=$(permanent route list | jq -er '.items[0].id')
copies() { permanent service show "$1" | jq -c '[.observed[]? | {replica, state}]'; }
ready() { copies "$1" | jq -e --argjson count "$2" '[.[] | select(.state == "ready")] | length == $count' >/dev/null; }
wait_for 'three ready copies of web' 120 ready "$web" 3
wait_for 'two ready copies of api' 120 ready "$backend" 2
say stack_ready

# A local mesh grant can be open while the control-side placement attestation
# is missing. Check the actual placements before testing loss or ingress.
spread() { # SERVICE NAME
  local placement
  placement=$(permanent service show "$1" | jq -c '{
    ready: [.observed[]? | select(.state == "ready") | .replica],
    placements: [.replicaSteps[]? | {replica} + .remotePlacement]
  }')
  jq -e '
    .ready as $ready |
    [.placements[] | select(.state == "placed" and (.replica as $slot | $ready | index($slot) != null)) | .nodeId]
    | unique | length > 1
  ' <<<"$placement" >/dev/null ||
    fail "$2 has ready copies on fewer than two hosts: $placement"
}
spread "$web" web
spread "$backend" api
say ready_copies_on_multiple_hosts

member=$(cli member --organisation "$org" --project "$project" list | jq -er '.items[0].id')
cli ingress project --organisation "$org" --project "$project" grant "$member" >/dev/null
hostname() { cli ingress project --organisation "$org" --project "$project" hostname "$@"; }
hostname_status() { hostname status "$1" | jq -c '{state,certificate,nodeStatus,readyNodes}'; }
outside_change dns "$(jq -cn --arg all "$addresses" '{"www.example.com":{A:($all | split(","))}}')"
hostname claim "$route" --generation 1 --node "${nodes[1]}" --node "${nodes[2]}" --node "${nodes[3]}" >"$scratch/claim.json"
generation=$(jq -er .generation "$scratch/claim.json")
outside_change dns "$(hostname txt "$route" | jq -c '{(.name): {TXT: [.value]}}')"
verify() { hostname verify "$route" --generation "$generation" | jq -e '.state != "pending"' >/dev/null; }
wait_for 'the proof of the hostname' 30 verify
all_serve() { hostname status "$route" | jq -e '.state == "active" and (.readyNodes | length) == 3' >/dev/null; }
wait_for 'the hostname on three nodes' 180 all_serve
every_address() {
  local i
  for i in "${hosts[@]}"; do visit page "$(address "$i")" | jq -e '.status == 200' >/dev/null || return 1; done
}
wait_for 'a page from every address' 30 every_address
say stack_answers_on_a_public_hostname

# ---- machines go and come back while visitors keep asking ------------------------------

# Every container that runs, on the machines that are on.
running() {
  local i
  for i in "${hosts[@]}"; do
    [[ -n ${machines[i]:-} ]] || continue
    on_host "$i" "$tools/bin/ctr" --address "$scratch/host$i/run/containerd/containerd.sock" namespaces list -q |
      while read -r space; do
        on_host "$i" "$tools/bin/ctr" --address "$scratch/host$i/run/containerd/containerd.sock" \
          --namespace "$space" tasks list -q | sed "s/^/host$i /"
      done
  done
}
milliseconds() { date +%s%3N; }
visit visitors "$addresses" "$scratch/visits" 2>"$scratch/visitors.log" &
visitors=$!
report() { # NAME FROM: what the visitors saw since then, also kept as $seen
  seen=$(visit report "$addresses" "$scratch/visits" "$2" "$(milliseconds)")
  jq -c --arg name "$1" '{phase: $name} + .' <<<"$seen"
}
sleep 15
calm=$(milliseconds)
sleep 15
report calm "$calm"
jq -e 'length == 4 and all(.[]; .failed == 0)' <<<"$seen" >/dev/null || fail 'visits failed before a machine was lost'

# A visitor who tries the next address keeps getting pages, and so does one of
# each address that has power all the time.
others_answer() { # INDEX of the machine without power
  jq -e --arg lost "$(address "$1")" '
    all(del(.[$lost])[]; .longestGapMs < 10000 and .failed * 5 < .requests)' <<<"$seen" >/dev/null
}
ready_copies() { {
  copies "$web"
  copies "$backend"
} | jq -s '[.[][] | select(.state == "ready")] | length'; }
copies_on() { grep -c "^host$1 " "$scratch/running" || true; } # INDEX, in the last list of running containers
lose() {                                                       # INDEX NAME
  local since dark back held
  running >"$scratch/running"
  held=$(copies_on "$1")
  since=$(milliseconds)
  power_cut "$1"
  machines[$1]=''
  dark=$(milliseconds)
  # Longer than the lease of a container and the margin after it.
  sleep "${CNV_LOSS_SECONDS:-130}"
  report "$2 lost" "$since"
  others_answer "$1" || fail "the app stopped answering without host $1"
  # The lost address answers nobody from the moment its machine is dark.
  visit report "$addresses" "$scratch/visits" "$dark" "$(milliseconds)" |
    jq -e --arg lost "$(address "$1")" '.[$lost] | .failed == .requests' >/dev/null ||
    fail "the address of host $1 still answered"
  printf '{"phase":"%s lost","web":%s,"api":%s}\n' "$2" "$(copies "$web")" "$(copies "$backend")"
  # A copy without power is not ready, and the other ones are.
  [[ $(ready_copies) == $((5 - held)) ]] || fail "not $((5 - held)) ready copies without host $1"
  back=$(milliseconds)
  return_power "$1"
  wait_for "host $1 to serve again" 240 every_address
  wait_for "all copies after host $1 came back" 240 ready "$web" 3
  wait_for "all copies after host $1 came back" 240 ready "$backend" 2
  wait_for "the hostname on host $1" 60 all_serve
  printf '{"phase":"%s back","seconds":%s}\n' "$2" "$((($(milliseconds) - back) / 1000))"
  report "$2 back" "$back"
  others_answer "$1" || fail "the app stopped answering while host $1 came back"
  running >"$scratch/running"
  [[ $(wc -l <"$scratch/running") == 5 ]] || fail "not five containers: $(cat "$scratch/running")"
  kill -0 "$visitors" 2>/dev/null || fail 'the visitors stopped'
}
# Placement doesn't promise an equal share, and a host can be without a copy.
# So the one that goes is the one of the other two that has most.
find_busiest() {
  running >"$scratch/running"
  busiest=3
  if (($(copies_on 2) > $(copies_on 3))); then busiest=2; fi
  [[ $(copies_on "$busiest") -gt 0 ]] || fail "all copies are on one host: $(cat "$scratch/running")"
}
find_busiest
lose "$busiest" 'a host'
say a_lost_host_comes_back
lose 1 'the first address'
say the_first_address_comes_back

# ---- a machine that never comes back: an operator removes it ---------------------------

all_ready() { ready "$web" 3 && ready "$backend" 2; }
none_on() { # INDEX: five containers run, and that machine has none of them
  running >"$scratch/running"
  [[ $(wc -l <"$scratch/running") == 5 && $(copies_on "$1") == 0 ]]
}
find_busiest
since=$(milliseconds)
power_cut "$busiest"
machines[busiest]=''
removed=$(milliseconds)
lost_node=${nodes[busiest]}
cli node remove "$lost_node" --version "$(cli node show "$lost_node" | jq -er .version)" --force >/dev/null
# The copies move only when the last lease of the machine has ended.
sleep 60
if all_ready; then fail 'a copy of the removed host was replaced while it could still run'; fi
wait_for 'the copies of the removed host on the other hosts' 180 all_ready
printf '{"phase":"copies elsewhere","seconds":%s}\n' "$((($(milliseconds) - removed) / 1000))"
report 'a host removed' "$since"
others_answer "$busiest" || fail "the app stopped answering without the removed host $busiest"
none_on "$busiest" || fail "not five containers on the other hosts: $(cat "$scratch/running")"
# Its power comes back later. Nothing of it may run a second time.
return_power "$busiest"
wait_for 'containerd on the removed host' 60 on_host "$busiest" "$tools/bin/ctr" \
  --address "$scratch/host$busiest/run/containerd/containerd.sock" --timeout 1s version
sleep 30
none_on "$busiest" || fail "a removed host runs a copy again: $(cat "$scratch/running")"
say the_copies_of_a_removed_host_run_elsewhere
[[ $(events order) == 1 ]] || fail 'a lost host ordered another certificate'
kill -0 "$serve" 2>/dev/null || fail 'the control node stopped'
say host_loss_done
