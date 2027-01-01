#!/bin/sh
# A machine in a cluster gets the runtime `containers` and runs a real service
# with it, also after an update and after a release that breaks the runtime. Then
# somebody takes it away. Run inside the lab after: build.sh 1; build.sh 2;
# build.sh 3, all with CANAVERAL_OS_DAEMON. CANAVERAL_OS_CLI is the canaveral
# program of the same version. It needs the internet for containerd, runc and an
# image.
set -eu
here=$(dirname "$0")
. "$here/lib.sh"
node=${1:-containers-1}
. "$here/steps.sh"
. "$here/cluster.sh"
[ -n "${CANAVERAL_OS_DAEMON:-}" ] && [ -x "${CANAVERAL_OS_CLI:-}" ] || {
  echo "set CANAVERAL_OS_DAEMON and CANAVERAL_OS_CLI" >&2; exit 2
}
dir=$(node_dir "$node")
mirror=$work/mirror-$node mirror_port=8093
# Read by lib.sh. The machine needs room for images.
# shellcheck disable=SC2034
memory=3072
folder=$(track_folder dev)
trap 'node_stop "$node"; cluster_stop; mirror_stop' EXIT
trap 'exit 130' INT TERM
node_stop "$node"
rm -rf "${dir:?}" "${mirror:?}"
mkdir -p "$dir" "$folder"

offer() { # VERSION, a release with the real runtime
  node "$here/../tools/build/runtime-containers.mjs" "$1" "$lab_arch" "$dir/parts" "$work/downloads" ||
    die "cannot make the runtime"
  for part in raw json; do
    mv "$dir/parts/runtime-containers-$lab_arch.$part" "$folder/canaveral-dev_$1.runtime-containers-$lab_arch.$part"
  done
  publish "$1"
}
until_true() { # "description" SECONDS COMMAND...
  _what=$1 _end=$(($(date +%s) + $2)); shift 2
  until "$@"; do
    [ "$(date +%s)" -lt "$_end" ] || {
      log
      die "$_what"
    }
    sleep 3
  done
  echo "ok: $_what"
}
log() {
  [ -z "$service" ] || services show "$service" || :
  tail -n 20 "$cluster/log"
  run "cat /run/canaveral-os/runtimes.json; systemctl --no-pager --plain list-units --all 'canaveral*'; journalctl -b --no-pager -o cat -u canaveral-network -u canaveral-mesh -u canaveral-keeper -u canaveral-containerd -u canaveral-executor -u canaveral-core | grep -v level=info | tail -n 40" || :
}
service='' org='' project=''
# The services of the project that the trial makes.
services() { cluster_cli service --organisation "$org" --project "$project" "$@"; }
machine() { cluster_cli node show "$id" | jq -r "$1"; }
offered() { # STATE CHOSEN
  cluster_cli node runtimes "$id" | jq -e --arg state "$1" --argjson chosen "$2" \
    '[.. | objects | select(.id? == "containers" and .state == $state and .chosen == $chosen)] | length == 1' >/dev/null
}
serves() { # A new container says another word than the one before.
  services show "$service" | jq -e 'any(.observed[]?; .state == "ready")' >/dev/null || return 1
  said=$(run 'for p in /proc/[0-9]*; do [ "$(tr "\0" " " <$p/cmdline 2>/dev/null)" = "httpd -f -p 8080 -h /tmp " ] && nsenter -t ${p#/proc/} -n bash -c "exec 3<>/dev/tcp/127.0.0.1/8080; printf \"GET /index.html HTTP/1.0\r\n\r\n\" >&3; cat <&3" | tail -n 1; done' 20 | tr -d '\r' | tail -n 1)
  printf '%s\n' "$said" | grep -q '^[0-9a-f]\{8\}-[0-9a-f-]*$' && [ "$said" != "${before:-}" ]
}
asked() { # "description" OUTCOME ARGUMENT...
  _what=$1 _outcome=$2; shift 2
  out=$(cluster_cli node "$@" 2>&1) || [ "$_outcome" != accepted ] || die "$_what: $out"
  expect "$_what" "$out" "\"outcome\": *\"$_outcome\""
}
drains() { cluster_cli node "$1" "$id" --version "$(machine .version)" >/dev/null || die "cannot $1"; }
empty() { [ "$(run '[ ! -e /sys/fs/cgroup/canaveral-executor/cgroup.events ] || cat /sys/fs/cgroup/canaveral-executor/cgroup.events' | grep -c 'populated 1')" = 0 ]; }

step "1. a new machine joins a cluster and runs nothing"
mirror_start
offer 1
node_install "$node"
truncate -s 24G "$dir/disk.raw"
# Read by cluster.sh.
# shellcheck disable=SC2034
cluster_mesh=yes
cluster_start || die "the test cluster does not start"
node_start "$node"
booted 1 0
code=$(cluster_cli join-token create --name "$node" | jq -r .joinString)
run "systemctl stop canaveral-core.service; rm -rf /var/lib/canaveral-core/*; (umask 077; printf '%s\n' '$code' > /run/code); systemd-run --quiet --wait --pipe --collect --uid=canaveral-core -p StateDirectory=canaveral-core -p StateDirectoryMode=0700 /usr/lib/canaveral-core/canaverald --output json join --system --name $node < /run/code; r=\$?; rm /run/code; echo; systemctl start canaveral-core.service && [ \$r = 0 ]" ||
  die "the machine cannot join"
active() { [ "$(cluster_node "$node")" = active ]; }
until_true "the machine is in the cluster" 60 active
id=$(cluster_cli node list | jq -r --arg name "$node" '.items[] | select(.name == $name) | .id')
for unit in network mesh keeper containerd executor; do
  [ "$(run "systemctl is-active canaveral-$unit.service || :" | tr -d '\r')" = inactive ] || die "canaveral-$unit runs without a runtime"
done
echo "ok: nothing that runs work is up"

step "2. choose containers"
follow dev install=approval
run "systemctl start --no-block canaveral-os-runtimes.service" >/dev/null || die "cannot look for runtimes"
until_true "the cluster shows what the machine can have" 120 offered available false
offset=$(log_size "$node")
asked "the choice" accepted choose-runtimes "$id" --runtime containers
booted 1 "$offset"
until_true "containers are active" 120 offered active true

step "3. run a service"
(cd "$cluster" && umask 077 && cluster_cli org create lab >org.json)
org=$(jq -r .organisation.id "$cluster/org.json")
(umask 077 && jq -rj .setupCredential "$cluster/org.json" >"$cluster/org-credential")
cluster_cli setup --credential-file "$cluster/org-credential" --accept >/dev/null || die "no organisation"
project=$(cluster_cli project --organisation "$org" create web | jq -r .id)
echo '{"control":false,"host":["container"]}' >"$cluster/roles.json"
jq -n --arg org "$org" '{kind: "dedicated", organisationId: $org}' >"$cluster/tenancy.json"
jq -n '{cpuMillicores: 0, memoryBytes: 0, diskBytes: 0, gpuMemoryBytes: 0} as $none |
  {permanent: {cpuMillicores: 1500, memoryBytes: 1073741824, diskBytes: 4000000000, gpuMemoryBytes: 0},
   ephemeral: $none, headroom: $none, failoverReserve: null}' >"$cluster/budgets.json"
cluster_cli node update "$id" --version "$(machine .version)" --roles-file "$cluster/roles.json" \
  --tenancy-file "$cluster/tenancy.json" --budgets-file "$cluster/budgets.json" >/dev/null || die "the machine gets no work"
# shellcheck disable=SC2016 # for the container
creates() {
  services create --image busybox:1.37 --name web --memory 64 --port 8080 -- \
    sh -c 'echo $(cat /proc/sys/kernel/random/uuid) > /tmp/index.html; exec httpd -f -p 8080 -h /tmp' >"$cluster/service.json"
}
# It is refused until the machine has said that it can run containers.
until_true "the cluster takes the service" 120 creates
service=$(jq -r .id "$cluster/service.json")
before=
until_true "the service answers" 240 serves
before=$said

step "4. nobody takes the runtime away from under it"
asked "taking it from a machine that takes new work" in_use choose-runtimes "$id" --none
drains drain
asked "taking it while the machine holds the service" in_use choose-runtimes "$id" --none
drains undrain
serves && die "the container was replaced"
[ "$said" = "$before" ] || die "the service does not answer: $said"
echo "ok: the same container still answers"

step "5. update the system and the runtime together"
offer 2
update
reboot_node
booted 2 "$reboot_off"
until_true "containers are active on release 2" 120 offered active true
until_true "the service answers again" 240 serves
before=$said

step "6. a release that breaks the runtime goes back"
marker 3 containers --fail
publish 3
update
reboot_node
booted 2 "$reboot_off"
expect "release 3 started" "$(starts 3 "$reboot_off")" '^[1-9]'
until_true "containers are active again" 120 offered active true
until_true "the service answers after going back" 240 serves

step "7. take it away"
services delete "$service" --version "$(services show "$service" | jq -r .version)" >/dev/null ||
  die "cannot delete the service"
drains drain
until_true "no container is left" 120 empty
offset=$(log_size "$node")
taken() { out=$(cluster_cli node choose-runtimes "$id" --none 2>&1) && printf '%s' "$out" | grep -q '"outcome": *"accepted"'; }
until_true "the machine gives it up" 120 taken
booted 2 "$offset"
until_true "the runtime is gone" 120 offered available false
run "test ! -e /usr/lib/canaveral-runtimes" || die "its files are still there"
run "test -e /var/lib/canaveral-containers/cache.ext4" || die "it took the data too"
[ "$(run 'systemctl is-active canaveral-executor.service || :' | tr -d '\r')" = inactive ] || die "the executor still runs"
printf '\nALL STEPS PASSED\n'
