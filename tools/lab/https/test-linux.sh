#!/usr/bin/env bash
# One node serves public HTTPS from start to finish, with nothing real
# outside: its own DNS server, certificate authority, registry and visitors
# live in a second network namespace. Everything runs in private mount,
# process and network namespaces, so the machine is as before afterwards.
# Usage: test-linux.sh CANAVERALD (built with the feature lab-acme-authority,
# with canaveral beside it)
set -Eeuo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $# == 1 && -x $1 && -x $(dirname "$1")/canaveral ]] || { echo 'usage: test-linux.sh CANAVERALD' >&2; exit 2; }
if [[ $EUID != 0 ]]; then exec sudo -n --preserve-env=CNV_HTTPS_RUNTIME,CNV_HTTPS_LOG_LINES bash "$0" "$1"; fi
# Clean-up kills every process it can see, so go on only as process 1.
if [[ ${CNV_HTTPS_INSIDE:-} != 1 || $$ != 1 ]]; then
  export CNV_HTTPS_INSIDE=1
  exec unshare --mount --pid --fork --kill-child --mount-proc --propagation private bash "$0" "$(realpath "$1")"
fi

daemon=$1
client="$(dirname "$daemon")/canaveral"
umask 077
# A service starts with this soft limit by default. The node raises its own.
ulimit -Hn 65536
ulimit -Sn 1024
unset SSL_CERT_FILE SSL_CERT_DIR
# The host runs only tools below directories that root alone can write to.
scratch=$(mktemp -d /var/lib/cnv-https.XXXXXXXX)
outside=192.0.2.1
public=192.0.2.10
# The registry client accepts only public addresses. This one belongs to the
# AS112 sink that answers for private ranges; here it never leaves the test.
registry=192.31.196.1
state=$scratch/node runtime=$scratch/node/runtime host=$scratch/host world=$scratch/world
cgroup=/sys/fs/cgroup/canaveral-https-$(head -c 4 /dev/urandom | od -An -tx1 | tr -d " \n")
made=()
# A step inside wait_for can end the test while its messages go to a file.
exec 3>&2
cleanup() {
  local result=$? pid left
  exec 2>&3
  trap - EXIT
  # Go on when a step fails, also when a full disk takes no message.
  set +e
  if ((result != 0)); then
    echo "FAILED after: ${step:-start}" >&2
    cat "$scratch/wait.err" >&2 2>/dev/null || true
    if [[ -n ${route:-} ]]; then hostname_status "$route" >&2 || true; fi
    for log in "$scratch"/*.log; do
      printf -- '--- %s\n' "${log##*/}" >&2
      awk '!(/"level":"INFO"/ && /RaftMsg|openraft/)' "$log" | grep -v 'heartbeat receipt\|loading plugin' | tail -n "${CNV_HTTPS_LOG_LINES:-25}" | cut -c1-1200 >&2 || true
    done
  fi
  # This is process 1 of its own process namespace: end everything else in it.
  kill -KILL -1 2>/dev/null || true
  for pid in $(jobs -p); do wait "$pid" 2>/dev/null || true; done
  for left in 1 2 3 4 5; do
    find "$cgroup" -depth -type d -exec rmdir {} + 2>/dev/null || true
    if [[ ! -d $cgroup ]]; then break; fi
    sleep .5
  done
  if [[ -d $cgroup ]]; then echo "the cgroup $cgroup remains" >&2; result=1; fi
  awk -v root="$scratch/" 'index($2, root) == 1 {print $2}' /proc/self/mounts | sort -r | xargs -r -n1 umount -l || result=1
  for left in ${made[@]+"${made[@]}"}; do umount -l "$left" && rmdir "$left" || result=1; done
  rm -rf --one-file-system "$scratch" || result=1
  exit "$result"
}
trap cleanup EXIT
fail() { printf 'https: %s\n' "$*" >&2; exit 1; }
say() { step=$1; printf 'ASSERT %s (%ss)\n' "$1" "$SECONDS"; }
wait_for() {
  local name=$1 limit=$((SECONDS + $2))
  shift 2
  until "$@" >/dev/null 2>"$scratch/wait.err"; do
    if ((SECONDS >= limit)); then cat "$scratch/wait.err" >&2; fail "timed out: $name"; fi
    sleep .5
  done
}
uuid() { cat /proc/sys/kernel/random/uuid; }
in_ns() { local ns=$1; shift; nsenter --net="/run/netns/$ns" -- "$@"; }

for program in node go openssl jq nft conntrack ip nsenter curl mkfs.ext4; do
  command -v "$program" >/dev/null || fail "missing $program"
done
mkdir -p "$runtime" "$host"/{run,state,images,queue,guard} "$world"
# The test's own namespaces, mesh markers and container state hide the machine's.
for directory in /run/netns /run/canaveral-mesh /run/canaveral-executor /run/containerd; do
  if mkdir "$directory" 2>/dev/null; then made+=("$directory"); fi
  mount -t tmpfs -o mode=0700 tmpfs "$directory"
done

# ---- the pinned container runtime ----------------------------------------------

case $(uname -m) in
  aarch64) go_arch=arm64 arch=aarch64 ;;
  x86_64) go_arch=amd64 arch=x86_64 ;;
  *) fail 'unsupported machine' ;;
esac
tools=${CNV_HTTPS_RUNTIME:-$scratch/tools}
pin() {
  jq -er --arg arch "$arch" --arg name "$1" ".[\$arch][] | select(.name == \$name) | $2" \
    "$here/../../../src/core/compute/backends/container/runtime-pins.json"
}
if [[ ! -x $tools/bin/containerd ]]; then
  mkdir -p "$tools/bin" "$scratch/download"
  for name in containerd runc; do
    curl --proto '=https' --proto-redir '=https' --fail --silent --show-error --location --retry 2 --max-time 180 \
      --output "$scratch/download/$name" "$(pin "$name" .url)"
    printf '%s  %s\n' "$(pin "$name" .sha256)" "$scratch/download/$name" | sha256sum --check --quiet
  done
  tar -xzf "$scratch/download/containerd" --no-same-owner -C "$tools" bin/containerd bin/ctr bin/containerd-shim-runc-v2
  install -m 0755 "$scratch/download/runc" "$tools/bin/runc"
  chmod -R go+rX "$tools"
  rm -rf "$scratch/download"
fi

# ---- the outside world -------------------------------------------------------

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj '/CN=HTTPS test authority' \
  -keyout "$world/ca.key" -out "$world/ca.pem" 2>/dev/null
for name in authority registry; do
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$name.example.com" \
    -keyout "$world/$name.key" -out "$world/$name.csr" 2>/dev/null
  openssl x509 -req -in "$world/$name.csr" -CA "$world/ca.pem" -CAkey "$world/ca.key" -days 2 \
    -extfile <(printf 'subjectAltName=DNS:%s.example.com\n' "$name") -out "$world/$name.pem" 2>/dev/null
done

# An image with one static program.
mkdir "$world/root" "$world/go"
(cd "$world/go" && HOME=$world CGO_ENABLED=0 GOOS=linux GOARCH=$go_arch GOFLAGS=-mod=mod GOCACHE=$world/go-cache \
  go build -trimpath -o "$world/root/web" "$here/web.go")
rm -rf "$world/go-cache"
chmod 0755 "$world/root" "$world/root/web"
tar --owner=0 --group=0 --numeric-owner --mtime=@0 -C "$world/root" -cf "$world/layer.tar" web
digest() { printf 'sha256:%s' "$(sha256sum "$1" | cut -d' ' -f1)"; }
jq -cn --arg arch "$go_arch" --arg layer "$(digest "$world/layer.tar")" \
  '{architecture:$arch,os:"linux",config:{Entrypoint:["/web"]},rootfs:{type:"layers",diff_ids:[$layer]}}' >"$world/config.json"
descriptor() { jq -cn --arg type "$2" --arg digest "$(digest "$1")" --argjson size "$(stat -c %s "$1")" '{mediaType:$type,digest:$digest,size:$size}'; }
manifest=application/vnd.oci.image.manifest.v1+json
config=application/vnd.oci.image.config.v1+json
layer=application/vnd.oci.image.layer.v1.tar
jq -cn --arg type "$manifest" --argjson config "$(descriptor "$world/config.json" "$config")" \
  --argjson layer "$(descriptor "$world/layer.tar" "$layer")" \
  '{schemaVersion:2,mediaType:$type,config:$config,layers:[$layer]}' >"$world/manifest.json"
jq -n --arg manifest "$manifest" --arg config "$config" --arg layer "$layer" --arg m "$(digest "$world/manifest.json")" \
  --arg c "$(digest "$world/config.json")" --arg l "$(digest "$world/layer.tar")" '
  {($m):{file:"manifest.json",type:$manifest},($c):{file:"config.json",type:$config},
   ($l):{file:"layer.tar",type:$layer}}' >"$world/image.json"
image_ref="registry.example.com:5000/lab/web@$(digest "$world/manifest.json")"

# Names and trust, seen only in this mount namespace.
printf 'nameserver %s\noptions timeout:1 attempts:2\n' "$outside" >"$scratch/resolv.conf"
printf '127.0.0.1 localhost\n' >"$scratch/hosts"
cat /etc/ssl/certs/ca-certificates.crt "$world/ca.pem" >"$scratch/trust.pem"
chmod 0644 "$scratch"/{resolv.conf,hosts,trust.pem}
mount --bind "$scratch/resolv.conf" "$(realpath /etc/resolv.conf)"
mount --bind "$scratch/hosts" /etc/hosts
mount --bind "$scratch/trust.pem" /etc/ssl/certs/ca-certificates.crt

for ns in outside host; do
  ip netns add "$ns"
  ip -n "$ns" link set lo up
done
ip -n host link add public type veth peer name node netns outside
ip -n outside addr add "$outside/24" dev node
ip -n outside addr add "$registry/32" dev lo
ip -n host addr add "$public/24" dev public
ip -n outside link set node up
ip -n host link set public up
ip -n host route add "$registry/32" via "$outside"
in_ns host sysctl -qw net.ipv4.ip_forward=1

in_ns outside node "$here/outside.mjs" "$world" "$outside" "$registry" >"$scratch/outside.log" 2>&1 &
wait_for 'the outside world' 10 grep -q '"event":"ready"' "$scratch/outside.log"
outside_change() { in_ns outside curl --fail --silent --show-error --data "$2" "http://127.0.0.1:9000/$1"; }
visit() { in_ns outside node "$here/client.mjs" "$1" "$world/ca.pem" "$public" "${@:2}"; }
events() { jq -c --arg event "$1" --arg name "$2" 'select(.event == $event and .name == $name)' "$scratch/outside.log" | wc -l; }

# ---- the node ----------------------------------------------------------------

printf 'HTTPS fixture operator password\n' >"$scratch/password"
head -c 32 /dev/urandom >"$scratch/wrapping.key"
printf '[]\n' >"$scratch/imports.json"
# Not through in_ns: a signal must reach the program itself.
start_serve() {
  CANAVERAL_HOST_EXECUTOR_QUEUE=$host/queue nsenter --net=/run/netns/host -- "$daemon" --output json serve --state-dir "$state" --runtime-dir "$runtime" \
    --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444 --enrolment-bind "$public:18443" --mesh-advertise 198.18.124.1:51820 \
    --control true --host true --ordinary-renewal true --registry-imports "$scratch/imports.json" \
    --acme-directory https://authority.example.com:14000/directory --acme-accept-terms true \
    --acme-wrapping-key-file "$scratch/wrapping.key" >>"$scratch/serve.log" 2>&1 &
  serve=$!
}
cli() { in_ns host "$client" --output json --api http://127.0.0.1:18080 --session-file "$scratch/session.json" "$@"; }
org=$(uuid) project=$(uuid) image=$(uuid) service=$(uuid)
jq -n --arg org "$org" --arg project "$project" --arg image "$image" --arg ref "$image_ref" \
  '[{project:{organisationId:$org,projectId:$project},imageId:$image,reference:$ref}]' >"$scratch/imports.json"
start_serve
wait_for 'the setup credential' 60 test -f "$state/operator-setup.token"
setup() {
  cli setup --credential-file "$state/operator-setup.token" --password-file "$scratch/password" \
    --recovery-key-file "$scratch/recovery-key.txt" --display-name 'Fixture operator' >"$scratch/account"
}
wait_for 'operator setup' 30 setup
cli login "$(jq -er .id "$scratch/account")" --password-file "$scratch/password" >/dev/null
installation=$(jq -er .installationId "$state/identity.json")
node=$(jq -er .nodeId "$state/identity.json")

in_ns host bash "$here/../mesh/provision-linux.sh" prepare --acknowledge-host-forwarding --namespace mesh --host-link meshhost \
  --installation "$installation" --node "$node" --endpoint 198.18.124.1 --gateway 169.254.241.1 --peer "198.18.124.2=$outside" >/dev/null
mkdir "$scratch/bpffs" "$scratch/adapter"
mount -t bpf -o mode=0700 bpf "$scratch/bpffs"
in_ns mesh "$daemon" --output json mesh-worker --socket "$runtime/mesh.sock" --bpffs "$scratch/bpffs" --adapter-runtime "$scratch/adapter" \
  --project-guard "$host/guard/project.json" --inside g-in --outside g-out --underlay mesh-lan >"$scratch/mesh.log" 2>&1 &
gate_open() {
  "$daemon" --output json status --local --state-dir "$state" --runtime-dir "$runtime" | jq -e '.daemonRunning and .mesh.gate == "open"' >/dev/null
}
wait_for 'the mesh gate' 90 gate_open
say mesh_ready

cli org create https-lab --id "$org" --self-owner >/dev/null
cli project --organisation "$org" create web --id "$project" >/dev/null
api="http://127.0.0.1:18080/api/v1/organisations/$org/projects/$project"
request() {
  in_ns host curl --fail --silent --show-error --max-time 30 \
    --config <(jq -r '"header = \"Authorization: Bearer " + .token + "\""' "$scratch/session.json") "$@"
}
request "$api/ephemeral-policy" | jq '.imageSources = ["registry"]' >"$scratch/policy.json"
request -X PUT -H 'Content-Type: application/json' -H "Operation-Id: $(uuid)" --data-binary @"$scratch/policy.json" "$api/ephemeral-policy" >/dev/null
printf '{"control":true,"host":["container","ingress"]}\n' >"$scratch/roles.json"
jq -n --arg org "$org" '{kind:"dedicated",organisationId:$org}' >"$scratch/tenancy.json"
jq -n '{cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
  {permanent:($zero + {cpuMillicores:1000,memoryBytes:1073741824,diskBytes:536870912}),
   ephemeral:$zero,headroom:$zero,failoverReserve:null}' >"$scratch/budgets.json"
update_node() {
  cli node update "$node" --version "$(cli node show "$node" | jq -er .version)" --roles-file "$scratch/roles.json" \
    --tenancy-file "$scratch/tenancy.json" --budgets-file "$scratch/budgets.json" >/dev/null
}
wait_for 'the node settings' 15 update_node

# ---- the container host ------------------------------------------------------

for controller in cpu memory pids; do
  grep -qw "$controller" /sys/fs/cgroup/cgroup.subtree_control || fail "the root cgroup does not delegate $controller"
done
mkdir "$cgroup"
truncate -s 512M "$host/images.ext4"
mkfs.ext4 -q "$host/images.ext4"
mount -o loop,nodev,nosuid "$host/images.ext4" "$host/images"
chmod 0700 "$host/images"
cat >"$host/containerd.toml" <<TOML
version = 3
root = "$host/images"
state = "$host/state"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "$host/run/containerd.sock"
TOML
(umask 022; PATH="$tools/bin:$PATH" in_ns host "$tools/bin/containerd" --config "$host/containerd.toml" >"$scratch/containerd.log" 2>&1) &
wait_for containerd 30 "$tools/bin/ctr" --address "$host/run/containerd.sock" --timeout 1s version
chmod 0600 "$host/run/containerd.sock"
tool() {
  local path
  path=$(readlink -f -- "$1")
  jq -cn --arg path "$path" --arg sha "$(sha256sum "$path" | cut -d' ' -f1)" '{path:$path,sha256:$sha}'
}
jq -n --arg org "$org" --arg host "$host" --arg version "$(pin containerd .version)" --arg cgroup "$cgroup" --arg runtime "$runtime" \
  --argjson ctr "$(tool "$tools/bin/ctr")" --argjson shim "$(tool "$tools/bin/containerd-shim-runc-v2")" \
  --argjson runc "$(tool "$tools/bin/runc")" --argjson ip "$(tool "$(command -v ip)")" --argjson nft "$(tool "$(command -v nft)")" \
  --argjson nsenter "$(tool "$(command -v nsenter)")" --argjson conntrack "$(tool "$(command -v conntrack)")" '
  {organisation:$org,runtimeRoot:($host+"/runtime"),networkRoot:($host+"/network"),registryStaging:($host+"/registry-staging"),
   imageRoot:($host+"/images"),containerdSocket:($host+"/run/containerd.sock"),containerdVersion:$version,
   cgroupParent:$cgroup,cpuMillis:1000,memoryBytes:536870912,processLimit:256,imageCacheBytes:536870912,imageBytes:134217728,
   range:{base:"10.84.0.0",prefix:24,project_prefix:28},ingress:true,
   routedNetwork:{namespace:"/run/netns/mesh",interface:"cnvwg0",meshRuntime:$runtime,projectGuard:($host+"/guard/project.json")},
   ctr:$ctr,shim:$shim,runc:$runc,ip:$ip,nft:$nft,nsenter:$nsenter,conntrack:$conntrack}' >"$host/executor.json"
start_executor() {
  nsenter --net=/run/netns/host -- "$daemon" --output json host-executor --state-dir "$state" --queue "$host/queue" --config "$host/executor.json" \
    >>"$scratch/executor.log" 2>&1 &
  executor=$!
}
wait_for 'the host membership' 60 test -f "$state/node-enrolment.json"
start_executor

jq -n --arg image "$image" --arg arch "$arch" '
  {schemaVersion:1,name:"web",workload:{kind:"service",config:{architecture:$arch,replicas:2,containers:[{name:"web",image:{id:$image},
   resources:{cpuMillicores:200,memoryBytes:67108864,diskBytes:16777216,gpuMemoryBytes:0},ports:[{name:"http",port:8080}],
   healthCheck:{port:"http",intervalSeconds:5,timeoutSeconds:1,successThreshold:1,failureThreshold:2},
   restartPolicy:"never",volumes:[],secrets:[]}]}}}' >"$scratch/service.json"
permanent() { cli permanent --organisation "$org" --project "$project" "$@"; }
permanent service create "$service" --spec "$scratch/service.json" >/dev/null
service_ready() {
  kill -0 "$executor" 2>/dev/null || fail 'the container host stopped'
  permanent service show "$service" | jq -e '[.observed[]? | select(.state == "ready")] | length == 2' >/dev/null
}
wait_for 'two ready replicas' 180 service_ready
say service_ready

# ---- one hostname from claim to page -------------------------------------------

operator() { cli ingress operator "$@" >/dev/null; }
operator set-addresses "$node" --address "$public"
operator set-shared-web-listeners "$node" --address "$public" --port 80 --port 443
member=$(cli member --organisation "$org" --project "$project" list | jq -er '.items[0].id')
cli ingress project --organisation "$org" --project "$project" grant "$member" >/dev/null
hostname() { cli ingress project --organisation "$org" --project "$project" hostname "$@"; }
hostname_status() { hostname status "$1" | jq -c '{state,certificate,nodeStatus,readyNodes}'; }
hostname_is() { # ROUTE FILTER
  local seen
  seen=$(hostname status "$1") || return 1
  jq -e "$2" >/dev/null <<<"$seen" || { jq -c '{state,verification,certificate,nodeStatus}' <<<"$seen" >&2; return 1; }
}
claim() { # NAME HOSTNAME, sets route
  route=$(uuid)
  jq -n --arg name "$1" --arg hostname "$2" --arg service "$service" '
    {schemaVersion:1,name:$name,workload:{kind:"route",config:{listener:{kind:"https",hostname:$hostname},
     backend:{kind:"service",serviceId:$service,port:"http"},audience:"public"}}}' >"$scratch/route.json"
  permanent route create "$route" --spec "$scratch/route.json" >/dev/null
  hostname claim "$route" --generation 1 --node "$node" >"$scratch/claim.json"
  generation=$(jq -er .generation "$scratch/claim.json")
}
verify() { hostname verify "$route" --generation "$generation" | tee "$scratch/verify.json"; }
prove() { # HOSTNAME: publish the TXT record that the claim asks for
  local record
  record=$(hostname txt "$route")
  outside_change dns "$(jq -c '{(.name): {TXT: [.value]}}' <<<"$record")"
  # A failed attempt has to be five seconds ago.
  wait_for "the proof of $1" 20 verify
  jq -e '.state != "pending"' "$scratch/verify.json" >/dev/null || fail "$1 was not verified: $(cat "$scratch/verify.json")"
}

claim site www.example.com
site=$route site_generation=$generation
hostname verify "$site" --generation "$site_generation" >/dev/null 2>&1 || true
hostname_is "$site" '.state == "pending" and .verification.result == "token_missing" and all(.nodeStatus[]; .reason == "verification_required") and
  .certificate.state == "not_requested"'
visit closed www.example.com
say unproven_name_opens_nothing

outside_change dns "{\"www.example.com\":{\"A\":[\"$public\"]}}"
prove www.example.com
wait_for 'the certificate and the page' 120 hostname_is "$site" \
  '.state == "active" and .certificate.state == "ready" and all(.nodeStatus[]; .reason == "serving") and (.readyNodes | length) == 1'
first=$(visit page www.example.com)
jq -e '.status == 200 and .body.host == "www.example.com" and .body.path == "/page?x=1" and .body.proto == ["https"] and
  .body.for == ["192.0.2.1"]' <<<"$first" >/dev/null || fail "unexpected page: $first"
jq -e '.status == 308 and .location == "https://www.example.com/a?b=1"' <<<"$(visit redirect www.example.com)" >/dev/null || fail 'no redirect'
if visit page other.example.com 2>/dev/null; then fail 'an unknown name got an answer'; fi
say serves_and_redirects

visit hold www.example.com "$scratch/hold" 2>"$scratch/hold.log" &
wait_for 'the held WebSocket' 10 grep -qx '[0-9]* [0-9]*' "$scratch/hold"

# ---- names that wait say why ----------------------------------------------------

claim lost lost.example.com
prove lost.example.com
wait_for 'the missing address' 60 hostname_is "$route" \
  '.certificate.failureReason == "address_not_found" and .certificate.nextAttemptAt > .certificate.lastAttemptAt and
  (.summary[0] | contains("DNS has no address"))'
lost=$route lost_generation=$generation
outside_change refuse '{"busy.example.com":"rateLimited"}'
outside_change dns "{\"busy.example.com\":{\"A\":[\"$public\"]}}"
claim busy busy.example.com
prove busy.example.com
wait_for 'the authority limit' 60 hostname_is "$route" '.certificate.failureReason == "authority_limited" and .certificate.nextAttemptAt != null'
busy=$route busy_generation=$generation
say waiting_names_say_why

# ---- traffic, and a renewal in the middle of it -----------------------------------

traffic=$(visit traffic www.example.com)
printf '%s\n' "$traffic"
jq -e '.replicas == 2' <<<"$traffic" >/dev/null || fail 'one replica got all requests'
say traffic_within_limits

# Every request succeeds while the certificate changes.
renewal_ends=$((SECONDS + 150)) serial=$(jq -r .serial <<<"$first")
while [[ $serial == "$(jq -r .serial <<<"$first")" ]]; do
  ((SECONDS < renewal_ends)) || fail 'timed out: the renewed certificate'
  serial=$(visit page www.example.com | jq -er 'select(.status == 200) | .serial') || fail 'a request failed during the renewal'
  sleep .5
done
[[ $(events issued www.example.com) == 2 ]] || fail 'the certificate changed without a renewal'
# Eight messages take two seconds, longer than the next refresh of the node.
# A busy disk may delay them, but the connection must stay.
read -r before slowest_before <"$scratch/hold"
still_open() {
  read -r messages slowest <"$scratch/hold"
  [[ $messages != closed ]] || fail 'the renewal closed an open WebSocket'
  [[ $messages -ge $((before + 8)) ]]
}
wait_for 'more messages on the open WebSocket' 20 still_open
printf '{"webSocketMessages":%s,"slowestReplyMs":%s,"slowestReplyMsBefore":%s}\n' "$messages" "$slowest" "$slowest_before"
[[ $slowest -le 5000 ]] || fail "the open WebSocket paused for $slowest ms"
say renews_without_interruption

# ---- a host restart reuses what it has ----------------------------------------------

orders=$(events order www.example.com)
kill -TERM "$executor" "$serve"
wait "$executor" "$serve" || true
wait_for 'the closed WebSocket' 30 grep -qx closed "$scratch/hold"
visit closed www.example.com
start_serve
wait_for 'the mesh gate' 90 gate_open
start_executor
page() { visit page www.example.com | jq -e '.status == 200' >/dev/null; }
wait_for 'the page after a restart' 120 page
[[ $(events order www.example.com) == "$orders" ]] || fail 'the restart ordered another certificate'
say restart_serves_again

# ---- withdrawal -----------------------------------------------------------------------

rm "$scratch/hold"
visit hold www.example.com "$scratch/hold" 2>"$scratch/hold.log" &
wait_for 'the held WebSocket' 10 grep -qx '[0-9]* [0-9]*' "$scratch/hold"
hostname withdraw "$lost" --generation "$lost_generation" >/dev/null
hostname withdraw "$busy" --generation "$busy_generation" >/dev/null
page
hostname withdraw "$site" --generation "$site_generation" >/dev/null
wait_for 'the closed WebSocket' 30 grep -qx closed "$scratch/hold"
wait_for 'the released names' 60 hostname_is "$site" '.state == "released" and .readyNodes == []'
for left in "$lost" "$busy"; do wait_for 'the released names' 60 hostname_is "$left" '.state == "released"'; done
visit closed www.example.com
jq -e '.rows == []' "$host/queue/ingress-attachments.json" >/dev/null || fail 'a source address remains'
if grep -l 'PRIVATE KEY' "$scratch"/*.log; then fail 'a log holds a private key'; fi
say withdrawal_closes_everything
