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
  said=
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
empty() { # A line that the console lost does not count.
  held=$(run 'cat /sys/fs/cgroup/canaveral-executor/cgroup.events 2>/dev/null; echo looked') || return 1
  printf '%s\n' "$held" | grep -q '^looked' && ! printf '%s\n' "$held" | grep -q 'populated 1'
}
check=/usr/lib/canaveral-runtimes/containers/check
hangs() { # SERVICE WHY, a service that hangs is up for the system.
  run "systemctl kill --signal=STOP canaveral-$1.service" || die "cannot hold $1"
  expect "the check notices that $1 hangs" "$(run "$check 2>&1; systemctl is-active canaveral-$1.service" 60)" "canaveral-$1 $2"
  run "systemctl kill --signal=CONT canaveral-$1.service" || die "cannot let $1 go on"
  run "$check" 60 >/dev/null || die "the check fails on a machine that works"
}
workers='network mesh keeper containerd executor'
work_is() { # STATE, of everything that runs work
  for unit in $workers; do
    [ "$(run "systemctl is-active canaveral-$unit.service || :" | tr -d '\r')" = "$1" ] || return 1
  done
}
take_away() { # Waits until the machine no longer holds work.
  until_true "no container is left" 120 empty
  offset=$(log_size "$node")
  until_true "the machine gives it up" 120 taken
  booted "$1" "$offset"
  gone
}
gone() {
  until_true "the runtime is gone" 120 offered available false
  run "test ! -e /usr/lib/canaveral-runtimes" || die "its files are still there"
  work_is inactive || die "something that runs work is up"
}
taken() { out=$(cluster_cli node choose-runtimes "$id" --none 2>&1) && printf '%s' "$out" | grep -q '"outcome": *"accepted"'; }

step "1. a new machine has containers before it can reach its cluster"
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
follow dev install=approval
code=$(cluster_cli join-token create --name "$node" | jq -r .joinString)
# What the installer leaves for a machine that has to join.
run "systemctl stop canaveral-core.service; rm -rf /var/lib/canaveral-core/*; cd /var/lib/canaveral-os && (umask 077; mkdir join; printf '%s\n' '$code' > join/code; echo $node > join/name); echo containers > runtimes.conf; sync; cd /" ||
  die "cannot prepare the join"
kill -STOP "$(cat "$cluster/pid")"
offset=$(log_size "$node")
run "systemctl start --no-block canaveral-os-runtimes.service" >/dev/null || die "cannot fetch the runtime"
node_wait "$node" 'canaveral-health: OK release 1, which has not joined its cluster yet' "$offset" 600 || die "the machine is not healthy"
boot_console 1
expect "containers are active" "$(run "cat /run/canaveral-os/runtimes.json")" '"id":"containers","state":"active"'
begun() { run "test -e /var/lib/canaveral-core/node-enrolment.json"; }
until_true "the machine has begun to join" 120 begun
work_is inactive || die "something runs work for a cluster that the machine is not in"
offset=$(log_size "$node")
kill -CONT "$(cat "$cluster/pid")"
active() { [ "$(cluster_node "$node")" = active ]; }
until_true "the machine is in the cluster" 180 active
until_true "what runs work is up" 60 work_is active
[ "$(starts 1 "$offset")" = 0 ] || die "that took another start"
# The first check could not run a container yet.
passed() { run "journalctl -b -o cat -u canaveral-os-runtimes-retry | grep 'containers works now' && grep -qx containers /run/canaveral-os/runtimes/ready" >/dev/null; }
until_true "a container ran before the machine offers any" 90 passed
id=$(cluster_cli node list | jq -r --arg name "$node" '.items[] | select(.name == $name) | .id')
until_true "the cluster knows it" 120 offered active true
hangs executor 'cannot run containers'
hangs mesh 'does not answer'
kill -STOP "$(cat "$cluster/pid")"
sleep 20
run "$check" 60 >/dev/null || die "the check wants the cluster to answer"
kill -CONT "$(cat "$cluster/pid")"
echo "ok: the check passes without the cluster"
# It has no role yet, so it takes no work and nobody has to drain it.
take_away 1

step "2. choose containers"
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
creates() { # NAME [OPTION...]
  name=$1; shift
  services create --image busybox:1.37 --name "$name" --memory 64 --port 8080 "$@" -- \
    sh -c 'echo $(cat /proc/sys/kernel/random/uuid) > /tmp/index.html; exec httpd -f -p 8080 -h /tmp' >"$cluster/service.json"
}
# It is refused until the machine has said that it can run containers.
until_true "the cluster takes the service" 120 creates web
service=$(jq -r .id "$cluster/service.json")
waits() { # The machine still has the role, so this reason means that the runtime is missing.
  services show "$service" | tee "$cluster/late.json" | jq -e '[.replicaSteps[].remotePlacement | select(.state == "blocked") | .reason] == ["role_missing"]' >/dev/null &&
    [ "$(machine '(.roles // .cluster.roles).host | index("container") != null')" = true ]
}
before=
until_true "the service answers" 240 serves
before=$said

step "4. nobody takes the runtime away from under it"
asked "taking it from a machine that takes new work" in_use choose-runtimes "$id" --none
drains drain
asked "taking it while the machine holds the service" in_use choose-runtimes "$id" --none
drains undrain
same() { serves || [ "$said" = "$before" ]; }
until_true "the service still answers" 60 same
[ "$said" = "$before" ] || die "the container was replaced"
echo "ok: the same container still answers"
# Its check fails once, as on a machine that is too slow after a power cut.
says() { run "journalctl -b -o cat -u canaveral-executor | grep 'a runtime of this host changed' | tail -n 1" | grep -q "$1"; }
run "printf '#!/bin/sh\nexit 1\n' > /run/fails && chmod +x /run/fails && mount --bind /run/fails $check && systemctl restart canaveral-health.service" 180 ||
  die "the health check ended badly"
until_true "a runtime that fails its check is not offered" 60 says Absent
until_true "the cluster knows it" 120 offered failed true
until_true "the service answers meanwhile" 60 same
[ "$said" = "$before" ] || die "the container was replaced"
# The next look at the machine keeps it off until the check has passed.
changes() { run "journalctl -b -o cat -u canaveral-executor | grep -c 'a runtime of this host changed'" | tr -d '\r' | tail -n 1; }
was=$(changes)
run "umount $check; cp $check /run/real; printf '#!/bin/sh\ntouch /run/looks\nsleep 12\nexec /run/real\n' > /run/fails; chmod +x /run/real; mount --bind /run/fails $check; systemctl restart --no-block canaveral-health.service" ||
  die "cannot check the machine again"
until_true "the check runs again" 60 run "test -e /run/looks"
sleep 5
[ "$(changes)" = "$was" ] || die "it is offered before its check has passed"
run "! grep -qsx containers /run/canaveral-os/runtimes/ready" || die "it gets work before its check has passed"
until_true "it is offered again, without a restart" 120 says Ready
# The shell of the slow check had that file open.
run "umount $check" || die "cannot repair the check"
until_true "the cluster knows that too" 120 offered active true
until_true "the same container answers all the time" 60 same
[ "$said" = "$before" ] || die "the container was replaced"

step "5. update the system and the runtime together"
offer 2
update
reboot_node
booted 2 "$reboot_off"
until_true "containers are active on release 2" 120 offered active true
until_true "the service answers again" 240 serves
before=$said

step "6. a release that breaks the runtime goes back"
offer 3
# Every program starts and is the one that the runtime names, and containerd
# answers, but its runc starts nothing.
broken=$folder/canaveral-dev_3.runtime-containers-$lab_arch.raw
fsck.erofs --extract="$dir/broken" "$broken" >/dev/null
own=$dir/broken/usr/lib/canaveral-runtimes/containers
was=$(sha256sum <"$own/bin/runc" | cut -d ' ' -f 1)
printf '#!/bin/sh\n[ "$1" = --version ]\n' >"$own/bin/runc"
sed -i "s/$was/$(sha256sum <"$own/bin/runc" | cut -d ' ' -f 1)/" "$own/receipt.json"
grep -Fq "$was" "$own/receipt.json" && die "the receipt does not name the broken program"
rm "$broken"
mkfs.erofs --quiet -zlz4hc -C65536 -T0 --all-root "$broken" "$dir/broken"
rm -r "${dir:?}/broken"
sign dev
update
reboot_node
booted 2 "$reboot_off"
expect "its check refuses the runtime" "$(node_log "$node" "$reboot_off" | grep -a "canaveral-health: FAIL")" "a chosen runtime does not work"
expect "release 3 started" "$(starts 3 "$reboot_off")" '^[1-9]'
until_true "containers are active again" 120 offered active true
until_true "the service answers after going back" 240 serves

step "7. take it away"
services delete "$service" --version "$(services show "$service" | jq -r .version)" >/dev/null ||
  die "cannot delete the service"
drains drain
until_true "no container is left" 120 empty
hangs executor 'cannot run containers'
# This machine waits for somebody to restart it, and takes work again too early.
follow dev install=approval restart=no
offset=$(log_size "$node")
until_true "the machine gives it up" 120 taken
drains undrain
until_true "the machine no longer offers containers" 60 says Absent
# With a processor named, the command does not look at the machines itself.
creates late --arch "$(uname -m)" || die "the cluster does not take the late service"
service=$(jq -r .id "$cluster/service.json")
until_true "the cluster has no machine for a new service" 60 waits
sleep 20
waits || die "the service has a machine"
empty || die "a container runs"
offered active false || die "the runtime is gone before the restart"
reboot_node
booted 2 "$reboot_off"
gone
run "test -e /var/lib/canaveral-containers/cache.ext4" || die "it took the data too"
printf '\nALL STEPS PASSED\n'
