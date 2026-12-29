#!/usr/bin/env bash
# shellcheck disable=SC2329 # The check and wait_for helpers invoke these functions.
# Each group starts with a new project in the disposable installed lab.
# The SSH command, addresses and local API tunnel are provided by the caller.
set -euo pipefail
umask 077
: "${CVL_TEST_TMP:?}" "${CVL_RESULTS:?}" "${CVL_NODES:?}" "${CVL_IMAGE:?}" "${CVL_SSH:?}" "${CVL_SESSION:?}" "${CVL_CLI:?}" "${CVL_PORT:?}"
group=$1
case "$group" in A|B|C|D|E|F|G|H|promotion) ;; *) exit 2 ;; esac
scratch=$(mktemp -d "$CVL_TEST_TMP/scenario-$group.XXXXXXXX")
org=$(cat "$CVL_TEST_TMP/org")
status=0
tunnel=
record_visitor=
record_updater=
trap 'printf "{\"groupError\":\"%s\",\"line\":%d}\n" "$group" "$LINENO" >>"$CVL_RESULTS"' ERR
# shellcheck disable=SC2329 # Invoked by the EXIT trap.
cleanup() {
  if [[ -n $record_updater ]]; then kill "$record_updater" 2>/dev/null || true; wait "$record_updater" 2>/dev/null || true; fi
  if [[ -n $record_visitor ]]; then kill "$record_visitor" 2>/dev/null || true; wait "$record_visitor" 2>/dev/null || true; fi
  if [[ -n $tunnel ]]; then kill "$tunnel" 2>/dev/null || true; wait "$tunnel" 2>/dev/null || true; fi
  rm -rf -- "$scratch"
}
trap cleanup EXIT
api() { "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" "$@"; }
project=$(api --output json project --organisation "$org" create "acceptance-$(basename "$scratch" | tr '[:upper:].' '[:lower:]-')" | jq -er .id)
cli() {
  local section=$1
  shift
  api --output json "$section" --organisation "$org" --project "$project" "$@"
}
check() {
  local name=$1 result=pass measurement exit_code=0
  shift
  "$@" >"$scratch/measurement" || exit_code=$?
  measurement=$(cat "$scratch/measurement")
  if ((exit_code != 0)); then result=fail; status=1; fi
  jq -cn --arg group "$group" --arg check "$name" --arg status "$result" --arg measurement "$measurement" \
    --argjson exit "$exit_code" '{group:$group,check:$check,status:$status,measurement:$measurement,exit:$exit}' >>"$CVL_RESULTS"
  return "$exit_code"
}
wait_for() {
  local retries=$1 attempt
  shift
  for ((attempt=1; attempt<=retries; attempt++)); do
    if "$@"; then return; fi
    sleep 2
  done
  return 1
}
make_secret() {
  openssl rand -hex 32 | tr -d '\n' >"$1"
  { read -r value <"$1" || true; printf '%s\n' "$value"; } | bash "${CVL_MASK:?}"
}
app=$scratch/app.json
app_start='mkdir -p /tmp/www; printf "acceptance\n" >/tmp/www/index.html; exec httpd -f -p 8080 -h /tmp/www'
file_start='mkdir -p /tmp/www; test -r /run/secrets/lab-secret; sha256sum /run/secrets/lab-secret | cut -d" " -f1 >/tmp/www/hash; exec httpd -f -p 8080 -h /tmp/www'
data_start='exec httpd -f -p 8080 -h /www'
make_stack() {
  jq -cn --arg image "$CVL_IMAGE" --arg app "$app_start" --arg file "$file_start" --arg data "$data_start" --arg group "$group" '
    def service(
      $name; $copies; $command
    ):
      {architecture:"x86_64",replicas:$copies,containers:{($name):{image:$image,cpu:"0.1",memory:"32MiB",
        command:["/bin/sh","-ec"],args:[$command],ports:{http:8080},clients:["http"]}}};
    {stack:"acceptance"} +
    if $group == "A" then {services:{
      web:(service("web";3;$app) | .containers.web.ports.other = 8081),
      api:service("api";2;$app), worker:(service("worker";1;$file) | .containers.worker.secrets=["lab-secret"] |
        .containers.worker.volumes={notes:"/data"}),
      egress:(service("egress";1;$app) | .internet=true)},volumes:{notes:{size:"64MiB"}}}
    elif $group == "B" then {services:{worker:(service("worker";1;$data) | .containers.worker.volumes={notes:"/data"})},volumes:{notes:{size:"64MiB"}}}
    else {services:{worker:(service("worker";1;$file) | .containers.worker.secrets=["lab-secret"])}} end
  ' >"$app"
}
plan() { cli stack plan "${1:-$app}" "${@:2}"; }
apply() { cli stack apply "${1:-$app}" --yes "${@:2}"; }
connect() {
  local service=$1 port=${2:-http}
  if (( $# >= 2 )); then shift 2; else shift; fi
  if [[ -n $tunnel ]]; then kill "$tunnel" 2>/dev/null || true; wait "$tunnel" 2>/dev/null || true; fi
  "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" --output json \
    connect --organisation "$org" --project "$project" "$service" "$port" --listen 19808 "$@" >"$scratch/connect.json" 2>"$scratch/connect.log" &
  tunnel=$!
  wait_for 80 jq -e '.address == "127.0.0.1:19808"' "$scratch/connect.json" >/dev/null
}
visit() { curl --fail --silent --max-time 3 "http://127.0.0.1:19808$1"; }
service_count() { cli service list | jq -er '.items | length'; }
volume_count() { cli volume list | jq -er '[.items[] | select(.name == "notes" or .spec.name == "notes")] | length'; }
secret_id=
create_secret() {
  make_secret "$scratch/old"
  secret_id=$(cli secret create lab-secret --file "$scratch/old" | jq -er .id)
}
assert_plan() {
  local planned before after
  before=$(service_count) && planned=$(plan "$app") && after=$(service_count) || return
  jq -e '.state == "ready" and (.steps | length) >= 5' <<<"$planned" >/dev/null && [[ $before == 0 && $after == 0 ]] || return 1
  printf 'services=%s→%s steps=%s' "$before" "$after" "$(jq '.steps | length' <<<"$planned")"
}
assert_apply() {
  local result sizes
  result=$(apply "$app") && jq -e '.complete == true' <<<"$result" >/dev/null || return 1
  sizes=$(cli service list | jq -ec '[.items[] | {name:.spec.name,copies:.spec.workload.config.replicas}] | sort_by(.name)') || return
  jq -e '. == [{name:"api",copies:2},{name:"egress",copies:1},{name:"web",copies:3},{name:"worker",copies:1}]' <<<"$sizes" >/dev/null || return 1
  cli service show web | jq -e '.spec.workload.config.containers[].ports | any(.name == "http" and .clients == true)' >/dev/null || return 1
  cli service show egress | jq -e '.spec.workload.config.internetAccess == true' >/dev/null || return 1
  cli service show worker | jq -e '.spec.workload.config.containers[] | (.volumes | length) == 1 and (.secrets | length) == 1' >/dev/null || return 1
  [[ $(volume_count) == 1 ]] || return 1
  wait_for 80 replicas_ready web 3 && wait_for 80 replicas_ready api 2 && wait_for 80 replicas_ready worker 1 || return 1
  printf 'web_ready=3 api_ready=2 worker_ready=1 egress_configured=1 volumes=1'
}
replicas_ready() {
  cli service show "$1" | jq -e --argjson count "$2" '.generation as $gen |
    [.observed[] | select(.state == "ready" and .generation == $gen) | .replica] | unique | length == $count' >/dev/null
}
assert_no_change() {
  local result
  result=$(apply "$1") || return
  jq -e '.complete == true and (.done | length) == 0 and .plan.state == "matches"' <<<"$result" >/dev/null || return 1
  printf 'changes=0'
}
assert_hand_edit() {
  local shown
  shown=$(cli service show web) || return
  jq '.spec | .workload.config.replicas = 2' <<<"$shown" >"$scratch/edit.json" || return
  cli service edit web --spec "$scratch/edit.json" --version "$(jq -er .version <<<"$shown")" >/dev/null || return 1
  local result
  result=$(plan "$app" 2>/dev/null) || true
  jq -e '[.steps[],.blockers[]] | any(.name == "web")' <<<"$result" >/dev/null || return 1
  apply "$app" --overwrite service/web >/dev/null || return 1
  printf 'edited_service=web replicas=2'
}
assert_interrupted() {
  local add=$scratch/add.json pid count=0 after
  jq '.services as $services | reduce range(0;16) as $i (. ; .services["cut-" + ($i | tostring)] = $services.api)' "$app" >"$add"
  # Use a direct child PID so the signal reaches the CLI process itself.
  "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" --output table \
    stack --organisation "$org" --project "$project" apply "$add" --yes >"$scratch/interrupted" 2>&1 &
  pid=$!
  for attempt in {1..100}; do
    if grep -Eq '^Created service .*cut-' "$scratch/interrupted"; then break; fi
    if ! kill -0 "$pid" 2>/dev/null; then wait "$pid" || true; return 1; fi
    sleep .05
  done
  kill -KILL "$pid" 2>/dev/null || return 1
  wait "$pid" 2>/dev/null || true
  count=$(cli service list | jq -er '[.items[] | select(.spec.name | startswith("cut-"))] | length') || return
  ((count > 0 && count < 16)) || return 1
  apply "$add" >/dev/null || return 1
  after=$(cli service list | jq -er '[.items[] | select(.spec.name | startswith("cut-"))] | length') || return
  [[ $after == 16 ]] || return 1
  apply "$app" >/dev/null || return 1
  printf 'created_before_kill=%s created_after_resume=%s' "$count" "$after"
}
without_volume=$scratch/no-volume.json
retain_volume() {
  jq 'del(.volumes,.services.worker.containers.worker.volumes)' "$app" >"$without_volume"
  apply "$without_volume" >/dev/null && [[ $(volume_count) == 1 ]] || return 1
  printf 'volumes=1'
}
delete_volume() {
  apply "$without_volume" --delete-volume notes >/dev/null || return 1
  local result
  for ((tries=0;tries<45;tries++)); do
    result=$(volume_count) || return
    if [[ $result == 0 ]]; then printf 'volumes=0'; return; fi
    sleep 2
  done
  return 1
}
export_stack() {
  cli stack export acceptance | jq -er .file >"$scratch/export.yaml" || return
  assert_no_change "$scratch/export.yaml"
}
check_hash() {
  local expected=$1 observed
  observed=$(visit /hash) && [[ $expected == "$observed" ]]
}
secret_hash() { sha256sum "$1" | cut -d' ' -f1; }
env_secret() {
  # shellcheck disable=SC2016 # Expanded inside the service.
  local script='mkdir -p /tmp/www; printf "%s" "$LAB_SECRET" | sha256sum | cut -d" " -f1 >/tmp/www/hash; exec httpd -f -p 8080 -h /tmp/www'
  jq -cn --arg script "$script" --arg id "$secret_id" --arg digest "${CVL_IMAGE##*@}" '
    {schemaVersion:1,name:"env-secret",workload:{kind:"service",config:{architecture:"x86_64",replicas:1,containers:[{
      name:"web",image:{registry:"registry.example.com:5000",repository:"lab/acceptance",digest:$digest},
      resources:{cpuMillicores:100,memoryBytes:33554432,diskBytes:0,gpuMemoryBytes:0},
      command:["/bin/sh","-ec"],args:[$script],ports:[{name:"http",port:8080,clients:true}],
      restartPolicy:"always",volumes:[],secrets:[{id:$id,environmentVariable:"LAB_SECRET"}]}]}}}' >"$scratch/env.json"
  cli service create --spec "$scratch/env.json" >/dev/null && connect env-secret && wait_for 80 check_hash "$(secret_hash "$scratch/old")" || return 1
  printf 'matching_hashes=1'
}
volume_value=$(openssl rand -hex 12)
match_value() {
  local value
  value=$(visit /cgi-bin/value) && [[ $value == "$volume_value" ]]
}
restart_worker() { cli service restart worker >/dev/null; }
worker_run() {
  cli service show worker | jq -ce '.generation as $gen | [.observed[] | select(.state == "ready" and .generation == $gen)] |
    select(length == 1) | .[0] | [.permitId,.generation,.restarts]'
}
worker_replaced() {
  local current
  current=$(worker_run) && [[ $current != "$1" ]]
}
volume_restart() {
  local before
  before=$(worker_run) && restart_worker && wait_for 90 worker_replaced "$before" && wait_for 90 match_value || return 1
  printf 'matched_bytes=%d' "${#volume_value}"
}
volume_version() {
  local before
  before=$(worker_run) || return
  jq '.services.worker.containers.worker.environment = {REHEARSAL_REVISION:"2"}' "$app" >"$scratch/new.json"
  apply "$scratch/new.json" >/dev/null && wait_for 90 worker_replaced "$before" && wait_for 90 match_value || return 1
  printf 'matched_bytes=%d' "${#volume_value}"
}
volume_reboot() {
  local node address before after
  node=$(cli service show worker | jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId') || return
  address=$(awk -v node="$node" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")
  [[ -n $address ]] || return 1
  before=$("$CVL_SSH" "$address" cat /proc/sys/kernel/random/boot_id) || return
  "$CVL_SSH" "$address" sudo -n systemctl reboot || true
  for ((attempt=0;attempt<90;attempt++)); do
    after=$("$CVL_SSH" "$address" cat /proc/sys/kernel/random/boot_id 2>/dev/null) || true
    if [[ -n $after && $after != "$before" ]]; then break; fi
    sleep 2
  done
  [[ -n $after && $after != "$before" ]] && wait_for 90 match_value || return 1
  printf 'reboots=1 matched_bytes=%d' "${#volume_value}"
}
replace_secret() {
  local version
  wait_for 80 check_hash "$(secret_hash "$scratch/old")" || return 1
  make_secret "$scratch/new"
  version=$(cli secret show "$secret_id" | jq -er .version) || return
  cli secret replace "$secret_id" --version "$version" --file "$scratch/new" >/dev/null || return 1
  restart_worker && wait_for 80 check_hash "$(secret_hash "$scratch/new")" || return 1
  printf 'matching_hashes=2'
}
scan() {
  local where=$1 address
  for address in $CVL_NODES; do
    "$CVL_SSH" "$address" sudo -n bash -euc '
      where=$1; pattern=$(mktemp /dev/shm/cvl-acceptance-pattern.XXXXXXXX)
      trap '\''rm -f -- "$pattern" "$pattern.data" "$pattern.matches" "$pattern.errors" "$pattern.files"'\'' EXIT
      cat >"$pattern"
      case "$where" in
        ps) ps axww -o args= >"$pattern.data" ;;
        proc) cat /proc/[0-9]*/cmdline >"$pattern.data" 2>/dev/null || true ;;
        logs) journalctl --no-pager -o cat >"$pattern.data" ;;
        disk)
          roots=(/var/lib/canaveral-core /var/lib/canaveral-containers /etc/canaveral-core /var/lib/.canaveral-core-install.json)
          for root in "${roots[@]}"; do
            [[ -e $root ]] || continue
            find "$root" -xdev -type f -print0 >"$pattern.files"
            xargs -0 -r grep -aFl -f "$pattern" -- <"$pattern.files" >"$pattern.matches" 2>"$pattern.errors" || true
            [[ ! -s $pattern.matches && ! -s $pattern.errors ]] || exit 1
            rm -f "$pattern.matches" "$pattern.errors"
          done
          exit 0 ;;
        *) exit 2 ;;
      esac
      result=0
      grep -aFq -f "$pattern" "$pattern.data" || result=$?
      [[ $result == 1 ]]
    ' bash "$where" <"$scratch/pattern" >/dev/null || return 1
  done
  printf 'nodes=6 matches=0'
}
scan_api() {
  local result
  { cli secret list && cli secret show "$secret_id" && cli service list && cli service show worker && cli service logs worker && api --output json node list; } >"$scratch/api" || return
  result=0
  grep -aFq -f "$scratch/pattern" "$scratch/api" || result=$?
  [[ $result == 1 ]] || return 1
  printf 'api_reads=6 matches=0'
}
here=$(cd "$(dirname "$0")" && pwd -P)
if [[ $group == [D-H] || $group == promotion ]]; then
  # shellcheck source=/dev/null
  source "$here/group-$group.sh"
  scenario
  exit "$status"
fi
make_stack
case "$group" in
  A)
    create_secret
    check 'plan before mutation' assert_plan || true
    check 'apply web, API, worker, volume, file secret, internet and private port' assert_apply || exit 1
    check 'apply again makes no changes' assert_no_change "$app" || true
    check 'hand edit appears in plan' assert_hand_edit || true
    check 'resume a killed partial apply' assert_interrupted || true
    if check 'omitted volume is retained' retain_volume; then
      check 'explicit volume deletion' delete_volume || true
    fi
    check 'export reapplies without changes' export_stack || true
    check 'environment secret on a separate service' env_secret || true ;;
  B)
    apply "$app" >/dev/null
    connect worker
    wait_for 90 visit "/cgi-bin/value?write=$volume_value" >/dev/null
    wait_for 90 match_value
    check 'data after container restart' volume_restart || true
    check 'data after service update' volume_version || true
    check 'data after node reboot' volume_reboot || true ;;
  C)
    create_secret
    apply "$app" >/dev/null
    connect worker
    check 'replacement read after restart' replace_secret || true
    [[ -s $scratch/new ]] || exit 1
    { cat "$scratch/old"; echo; cat "$scratch/new"; echo; base64 -w0 "$scratch/old"; echo; base64 -w0 "$scratch/new"; echo; } >"$scratch/pattern"
    check 'absence from ps' scan ps || true
    check 'absence from proc cmdline' scan proc || true
    check 'absence from logs' scan logs || true
    check 'absence from API responses' scan_api || true
    check 'absence from node state on disk' scan disk || true ;;
esac
exit "$status"
