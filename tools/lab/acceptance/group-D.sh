#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
probe_service() {
  local name=$1 internet=$2
  jq -cn --arg name "$name" --arg image "$CVL_IMAGE" --argjson internet "$internet" '
    {architecture:"x86_64",internet:$internet,containers:{($name):{
      image:$image,memory:"32MiB",command:["/bin/httpd","-f","-p","8080","-h","/www"],ports:{http:8080},clients:["http"]}}}'
}
# A dropped connection is "closed" only once the probe's own wait is over, so
# this waits longer than a visit does. No answer is never "closed".
probe() {
  local result
  result=$(curl --fail --silent --max-time 10 "http://127.0.0.1:19808/cgi-bin/reach?$1") || result=unavailable
  case "$result" in reachable|closed|broken) printf '%s' "$result" ;; *) printf unavailable ;; esac
}
reach() { [[ $(probe "$1") == "$2" ]]; }
isolate() {
  local slot result open=0
  for slot in 1 2 3 4 5 6; do
    result=$(probe "node$slot")
    printf 'node%d=%s ' "$slot" "$result"
    [[ $result == closed ]] || open=1
  done
  return "$open"
}
guest_tcp() {
  if "$CVL_SSH" "$1" timeout 4 bash -c 'exec 9<>"/dev/tcp/$1/$2"' bash "$2" "$3" </dev/null >/dev/null 2>&1; then
    printf reachable
  else
    printf closed
  fi
}
internet_diagnostics() {
  local address=$1 service=$2
  "$CVL_SSH" "$address" sudo -n bash -s -- "$service" <<'DIAGNOSTICS' | head -c 60000
set -u
service=$1
mesh=/run/netns/canaveral
inside() { nsenter --net="$1" "${@:2}" 2>/dev/null; }
journalctl -u canaveral-executor.service -n 1500 --no-pager -o cat 2>/dev/null |
  jq -Rrc 'fromjson? | .fields | select(.condition | strings | startswith("host_executor_internet_link_")) |
    {condition, cause: (.cause | strings | select(test("^[a-zA-Z0-9_]+$")) // "unreported")}' | tail -6
printf 'host ip_forward=%s\n' "$(cat /proc/sys/net/ipv4/ip_forward)"
printf 'host '; ip -j route get 1.1.1.1 | jq -c '[.[] | {dst, gateway, dev, prefsrc}]'
printf 'mesh links '; inside "$mesh" ip -j link show | jq -c '[.[] | {ifname, operstate, mtu}]'
printf 'mesh rules '; inside "$mesh" ip -j rule show | jq -c '[.[] | {priority, src, iif, table}]'
printf 'mesh routes '; inside "$mesh" ip -j route show table all |
  jq -c '[.[] | select(.type != "local" and .type != "broadcast") | {dst, gateway, dev, table}]'
found=0
for intent in /var/lib/canaveral-containers/queue/*-intent.json; do
  generation=$(jq -er --arg service "$service" \
    'select(.dispatch.work.object.id == $service) | .generation | select(test("^[a-f0-9-]{36}$"))' "$intent" 2>/dev/null) || continue
  found=$((found + 1))
  namespace=/var/lib/canaveral-containers/queue/$generation/netns
  printf 'workload addresses '; inside "$namespace" ip -j address show | jq -c '[.[] | {ifname, operstate, addr: [.addr_info[] | .local]}]'
  printf 'workload routes '; inside "$namespace" ip -j route show table all | jq -c '[.[] | {dst, gateway, dev, scope}]'
done
printf 'workloads=%d\n' "$found"
counters='[.nftables[].rule? | select(. != null) | {table, chain, handle, counters: [.expr[].counter? | select(. != null) | {packets, bytes}]} |
  select(.counters | length > 0)]'
for family in inet netdev; do
  printf 'host %s ' "$family"; nft -j list table "$family" cvl_internet 2>/dev/null | jq -c "$counters"
  printf 'mesh %s ' "$family"; inside "$mesh" nft -j list table "$family" cvl_internet | jq -c "$counters"
done
printf 'mesh ruleset\n'
inside "$mesh" nft list ruleset | head -250
printf 'host table\n'
nft list table inet cvl_internet 2>/dev/null | head -120
DIAGNOSTICS
}
internet() {
  local name=$1 expected=$2 shown node service address public fixture guest_public guest_fixture
  shown=$(cli service show "$name") || return
  node=$(jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId' <<<"$shown") || return
  service=$(jq -er '.id' <<<"$shown") || return
  address=$(awk -v node="$node" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return
  [[ -n $address ]] || return 1
  public=$(probe internet)
  fixture=$(probe fixture)
  guest_public=$(guest_tcp "$address" 1.1.1.1 443) || return
  guest_fixture=$(guest_tcp "$address" 192.31.196.1 5000) || return
  printf 'guest_public=%s workload_public=%s guest_fixture=%s workload_fixture=%s' \
    "$guest_public" "$public" "$guest_fixture" "$fixture"
  if [[ $public == "$expected" && $fixture == "$expected" &&
    $guest_public == reachable && $guest_fixture == reachable ]]; then return; fi
  internet_diagnostics "$address" "$service" >&2 || true
  return 1
}
# What the connected service is told about a name: the sorted addresses, or why
# there are none.
lookup() {
  local answer
  answer=$(curl --fail --silent --max-time 20 "http://127.0.0.1:19808/cgi-bin/lookup?$1") || { printf unavailable; return; }
  # The resolver's own address comes before the first "Name:".
  awk '/^\*\* server can.t find .*: [A-Z]+$/ {code = $NF} /^Name:/ {named = 1} named && /^Address/ {print $NF; count++}
    END {if (!count) print (code ? code : "silent")}' <<<"$answer" | LC_ALL=C sort -u | paste -sd, -
}
resolves() { [[ $(lookup "$1") == "$2" ]]; }
# The addresses of a service's copies, one line per copy with its machine. They
# are read from the network of each container, so no resolver is involved.
copy_addresses() {
  local shown service node address
  shown=$(cli service show "$1") || return
  service=$(jq -er .id <<<"$shown") || return
  for node in $(jq -r '[.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId] | unique[]' <<<"$shown"); do
    address=$(awk -v node="$node" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return
    [[ -n $address ]] || return 1
    "$CVL_SSH" "$address" sudo -n bash -s -- "$service" <<'COPIES' | sed "s/^/$address /" || return
set -u
queue=/var/lib/canaveral-containers/queue
for intent in "$queue"/*-intent.json; do
  generation=$(jq -er --arg service "$1" \
    'select(.dispatch.work.object.id == $service) | .generation | select(test("^[a-f0-9-]{36}$"))' "$intent" 2>/dev/null) || continue
  nsenter --net="$queue/$generation/netns" ip -j -4 address show scope global 2>/dev/null | jq -r '.[].addr_info[]?.local'
done
COPIES
  done
}
# The names that service $1, which is connected, can and cannot look up. A name
# of the project that has no copy is SERVFAIL here. A public resolver would say
# NXDOMAIN, so that answer means the question has left the cluster.
names() {
  local service=$1 copies addresses machines name expected answer public_reach wrong=0
  local public=REFUSED other_public=REFUSED local_name=REFUSED public_name=closed
  if [[ $service == opted ]]; then
    public=1.0.0.1,1.1.1.1 other_public=8.8.4.4,8.8.8.8 local_name=NXDOMAIN public_name=reachable
  fi
  copies=$(copy_addresses named) || return
  addresses=$(awk '{print $2}' <<<"$copies" | LC_ALL=C sort -u | paste -sd, -)
  machines=$(awk '{print $1}' <<<"$copies" | sort -u | wc -l | tr -d ' ')
  printf 'client=%s machines=%s ' "$service" "$machines"
  # With fewer, no answer has to name a copy on another machine.
  [[ $addresses == *,*,* ]] && ((machines > 1)) || return 1
  wait_for 30 resolves named.cvl "$addresses" || wrong=1
  while read -r name expected; do
    answer=$(lookup "$name")
    printf '%s=%s ' "$name" "$answer"
    [[ $answer == "$expected" ]] || { printf '(expected %s) ' "$expected"; wrong=1; }
  done <<NAMES
named $addresses
named.cvl $addresses
named.$project_name.cvl $addresses
missing.cvl SERVFAIL
named.another-project.cvl NXDOMAIN
nas.local $local_name
one.one.one.one $public
dns.google $other_public
NAMES
  # Applications look names up through the C library.
  answer=$(probe internal-name)
  public_reach=$(probe public-name)
  printf 'internal_name=%s public_name=%s' "$answer" "$public_reach"
  [[ $answer == reachable && $public_reach == "$public_name" ]] || wrong=1
  return "$wrong"
}
control_service() {
  wait_for 150 replicas_ready "$1" 1 && connect "$1" && wait_for 15 probe_reachable
}
probe_reachable() { [[ $(visit /) == acceptance ]]; }
after_restart() {
  local name node address seen=' ' count=0 before after expected outcome
  for name in opted default; do
    node=$(cli service show "$name" | jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId') || return
    address=$(awk -v node="$node" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return
    [[ -n $address ]] || return 1
    [[ $seen != *" $address "* ]] || continue
    seen+="$address "
    before=$(executor_invocation "$address") || return
    "$CVL_SSH" "$address" sudo -n systemctl restart canaveral-executor.service >/dev/null || return 1
    after=$(executor_invocation "$address") || return
    [[ -n $before && -n $after && $before != "$after" ]] || return 1
    count=$((count + 1))
  done
  for name in opted default; do
    if ! control_service "$name"; then return 75; fi
    expected=closed
    [[ $name != opted ]] || expected=reachable
    outcome=0
    wait_for 30 reach internet "$expected" || outcome=1
    internet "$name" "$expected" || return 1
    ((outcome == 0)) || return 1
    printf '\n'
    isolate || return 1
    printf '\n'
    names "$name" || return 1
    printf '\n'
  done
  printf 'executor_restarts=%d policies_rechecked=6' "$count"
}
executor_invocation() { "$CVL_SSH" "$1" systemctl show -p InvocationID --value canaveral-executor.service; }
scenario() {
  step='check control connectivity and apply policy probes'
  local address opted_reached=0 default_reached=0
  for address in $CVL_NODES; do
    timeout 4 bash -c 'exec 9<>"/dev/tcp/$1/22"' bash "$address"
  done
  jq -cn --argjson opted "$(probe_service opted true)" --argjson default "$(probe_service default false)" \
    --argjson named "$(probe_service named false)" '{stack:"reach",services:{opted:$opted,default:($default | del(.internet)),
      named:($named | .replicas = 3 | .containers.named.cpu = "0.1")}}' >"$app"
  apply "$app" >/dev/null
  wait_for 150 replicas_ready named 3 || true
  if control_service opted; then
    opted_reached=1
    check 'opted-in internet access' internet opted reachable || true
    check 'opted-in node isolation' isolate || true
    check 'opted-in internal and public names' names opted || true
  else
    skip_check 'opted-in internet access' 'could not reach the opted-in probe service'
    skip_check 'opted-in node isolation' 'could not reach the opted-in probe service'
    skip_check 'opted-in internal and public names' 'could not reach the opted-in probe service'
  fi
  if control_service default; then
    default_reached=1
    check 'default internet denial' internet default closed || true
    check 'default node isolation' isolate || true
    check 'default internal names only' names default || true
  else
    skip_check 'default internet denial' 'could not reach the default probe service'
    skip_check 'default node isolation' 'could not reach the default probe service'
    skip_check 'default internal names only' 'could not reach the default probe service'
  fi
  if ((opted_reached && default_reached)); then
    check 'all policies after executor restart' after_restart || true
  else
    skip_check 'all policies after executor restart' 'both probes must be reachable before restarting their executors'
  fi
}
