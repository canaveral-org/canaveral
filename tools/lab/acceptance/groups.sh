#!/usr/bin/env bash
# shellcheck disable=SC2329 # The check and wait_for helpers invoke these functions.
# Each group starts with a new project in the disposable installed lab.
# The SSH command, addresses and local API tunnel are provided by the caller.
set -Eeuo pipefail
umask 077
: "${CVL_TEST_TMP:?}" "${CVL_RESULTS:?}" "${CVL_NODES:?}" "${CVL_IMAGE:?}" "${CVL_SSH:?}" "${CVL_SESSION:?}" "${CVL_CLI:?}" "${CVL_PORT:?}"
group=$1
case "$group" in [A-M]) ;; *) exit 2 ;; esac
scratch=$(mktemp -d "$CVL_TEST_TMP/scenario-$group.XXXXXXXX")
org=$(cat "$CVL_TEST_TMP/org")
status=0
tunnel=
operator_session=$CVL_SESSION
record_visitor=
record_direct_visitor=
record_voter_probes=()
record_updater=
scenario_children=()
record_api_tunnel=
step='create project'
group_error() {
  jq -cn --arg group "$group" --arg step "$step" --argjson line "$1" \
    '{groupError:$group,step:$step,line:$line,status:"fail"}' >>"$CVL_RESULTS"
  printf 'group %s: %s failed (%s:%d)\n' "$group" "$step" "$2" "$1" >&2
}
trap 'group_error "$LINENO" "${BASH_SOURCE[0]##*/}"' ERR
here=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck disable=SC2329 # Invoked by the EXIT trap.
cleanup() {
  local outcome=$? child probe
  for child in "${scenario_children[@]}"; do kill "$child" 2>/dev/null || true; done
  for child in "${scenario_children[@]}"; do wait "$child" 2>/dev/null || true; done
  if [[ -n $record_api_tunnel ]]; then
    kill "$record_api_tunnel" 2>/dev/null || true
    wait "$record_api_tunnel" 2>/dev/null || true
  fi
  if [[ -n $record_updater ]]; then
    kill "$record_updater" 2>/dev/null || true
    wait "$record_updater" 2>/dev/null || true
  fi
  if [[ -n $record_visitor ]]; then
    kill "$record_visitor" 2>/dev/null || true
    wait "$record_visitor" 2>/dev/null || true
  fi
  for probe in ${record_direct_visitor:+"$record_direct_visitor"} ${record_voter_probes[@]+"${record_voter_probes[@]}"}; do
    kill "$probe" 2>/dev/null || true
    wait "$probe" 2>/dev/null || true
  done
  if [[ -n $tunnel ]]; then
    kill "$tunnel" 2>/dev/null || true
    wait "$tunnel" 2>/dev/null || true
  fi
  if ((outcome != 0)); then
    node "$here/diagnostics.mjs" "$scratch"/{connect,device-listener,upgrade,rollback,install-?,psql-?}.log >&2 || true
  fi
  rm -rf -- "$scratch"
}
trap cleanup EXIT
api() { "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" "$@"; }
error_code() { jq -Rrse 'split("\n") | map(fromjson? | objects | (.apiCode // .code) | strings) | last // empty'; }
project=$(api --output json project --organisation "$org" create "acceptance-$(basename "$scratch" | tr '[:upper:].' '[:lower:]-')" | jq -er .id)
cli() {
  local section=$1
  shift
  api --output json "$section" --organisation "$org" --project "$project" "$@"
}
check() {
  local name=$1 result=pass measurement exit_code=0
  shift
  step=$name
  printf 'group %s: %s\n' "$group" "$step" >&2
  "$@" >"$scratch/measurement" 2>"$scratch/check.log" || exit_code=$?
  measurement=$(cat "$scratch/measurement")
  if ((exit_code == 75)); then
    node "$here/diagnostics.mjs" "$scratch/check.log" >&2
    skip_check "$name" 'the restarted probe could not be reached'
    return "$exit_code"
  fi
  if ((exit_code != 0)); then
    result=fail
    status=1
    printf 'group %s: %s failed (exit %d)\n' "$group" "$step" "$exit_code" >&2
    node "$here/diagnostics.mjs" "$scratch/check.log" >&2
  fi
  jq -cn --arg group "$group" --arg check "$name" --arg status "$result" --arg measurement "$measurement" \
    --argjson exit "$exit_code" '{group:$group,check:$check,status:$status,measurement:$measurement,exit:$exit}' >>"$CVL_RESULTS"
  return "$exit_code"
}
skip_check() {
  jq -cn --arg group "$group" --arg check "$1" --arg reason "$2" \
    '{group:$group,check:$check,status:"not run",reason:$reason}' >>"$CVL_RESULTS"
  status=1
}
wait_for() {
  local retries=$1 attempt
  shift
  for ((attempt = 1; attempt <= retries; attempt++)); do
    if "$@"; then return; fi
    sleep 2
  done
  printf 'group %s: %s timed out waiting for %s after %d attempts\n' "$group" "$step" "$1" "$retries" >&2
  case "$1" in
    replicas_ready) diagnose_replicas "$2" "$3" ;;
    worker_replaced | worker_run) diagnose_replicas worker 1 ;;
    secrets_key_retired) diagnose_key_replacement ;;
  esac
  return 1
}
# shellcheck source=/dev/null
source "$here/control.sh"
diagnose_replicas() {
  local service=$1 wanted=$2 document id address
  local report="$scratch/readiness.log"
  if ! document=$(timeout 15 "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" \
    --session-file "$CVL_SESSION" --output json service --organisation "$org" --project "$project" show "$service" 2>"$report"); then
    node "$here/diagnostics.mjs" "$report" >&2
    return
  fi
  id=$(jq -er .id <<<"$document") || return
  jq -r --arg service "$service" --argjson wanted "$wanted" '
      "service=\($service) wantedReady=\($wanted) state=\(.state) generation=\(.generation)",
      (.conditions[]? | "condition=\(.)"), (.observed[]? | "observed=\(.)"),
      (.replicaSteps[]? | "placement=\(.)")' <<<"$document" >"$report"
  node "$here/diagnostics.mjs" "$report" >&2
  while read -r address _; do
    [[ $address =~ \.1[456]$ ]] || continue
    timeout 10 "$CVL_SSH" "$address" sudo -n journalctl --no-pager -u canaveral-executor.service \
      --grep "$id" -n 12 </dev/null >"$report" 2>&1 || true
    printf 'executor %s, service=%s\n' "$address" "$service" >&2
    if [[ ! -s $report ]]; then printf 'no executor entries naming this service\n' >&2; fi
    node "$here/diagnostics.mjs" "$report" >&2
  done <"$CVL_TEST_TMP/nodes.tsv"
}
make_secret() {
  openssl rand -hex 32 | tr -d '\n' >"$1" || return
  {
    read -r value <"$1" || true
    printf '%s\n' "$value"
  } | bash "${CVL_MASK:?}"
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
operator_sign_in() {
  local session=$1 seed account password=$scratch/operator-login-password outcome=0
  seed=$(awk 'NR == 1 {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return
  account=$(cat "$CVL_TEST_TMP/operator-account") || return
  "$CVL_SSH" "$seed" sudo -n cat /opt/cvl-acceptance/operator/password >"$password" </dev/null || return
  CVL_SESSION="$session" api login "$account" --password-file "$password" >/dev/null || outcome=$?
  rm -f -- "$password"
  ((outcome == 0)) || return "$outcome"
  jq -er .token "$session" | bash "${CVL_MASK:?}"
}
connection_session() {
  local session=$CVL_SESSION
  if [[ $session == "$operator_session" ]]; then
    # Enroll within the sign-in window even if this group's setup took minutes.
    session=$scratch/operator-connect.json
    if [[ ! -s $session ]]; then operator_sign_in "$session" || return; fi
  fi
  printf '%s\n' "$session"
}
connect() {
  local service=$1 port=${2:-http} session
  session=$(connection_session) || return
  if (($# >= 2)); then shift 2; else shift; fi
  if [[ -n $tunnel ]]; then
    kill "$tunnel" 2>/dev/null || true
    wait "$tunnel" 2>/dev/null || true
  fi
  "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$session" --output json \
    connect --organisation "$org" --project "$project" "$service" "$port" --listen 19808 "$@" >"$scratch/connect.json" 2>"$scratch/connect.log" &
  tunnel=$!
  printf 'connect service=%s port=%s control=%s\n' "$service" "$port" "$(awk 'NR == 1 {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")" >&2
  cli service show "$service" | jq -c '[.replicaSteps[]? | {replica,node:.remotePlacement.nodeId,state:.remotePlacement.state}]' >&2 || true
  started_tunnel() {
    kill -0 "$tunnel" 2>/dev/null && jq -e '.address == "127.0.0.1:19808"' "$scratch/connect.json" >/dev/null
  }
  wait_for 30 started_tunnel
}
visit() { curl --fail --silent --max-time 3 "http://127.0.0.1:19808$1"; }
service_count() { cli service list | jq -er '.items | length'; }
volume_count() { cli volume list | jq -er '[.items[] | select(.spec.name == "notes")] | length'; }
secret_id=
create_secret() {
  make_secret "$scratch/old" || return
  secret_id=$(cli secret create lab-secret --file "$scratch/old" | jq -er .id)
}
assert_plan() {
  local planned before after volumes_before volumes_after
  before=$(service_count) && volumes_before=$(volume_count) && planned=$(plan "$app") && after=$(service_count) && volumes_after=$(volume_count) || return
  jq -e '.state == "ready" and (.steps | length) == 5' <<<"$planned" >/dev/null || return 1
  [[ $before == 0 && $after == 0 && $volumes_before == 0 && $volumes_after == 0 ]] || return 1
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
  wait_for 150 replicas_ready web 3 && wait_for 150 replicas_ready api 2 && wait_for 150 replicas_ready worker 1 && wait_for 150 replicas_ready egress 1 || return 1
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
  jq -n '{workload:{config:{replicas:2}}}' >"$scratch/edit.json" || return
  cli service edit web --spec "$scratch/edit.json" --version "$(jq -er .version <<<"$shown")" >/dev/null || return 1
  cli service show web | jq -e '.spec.workload.config.replicas == 2' >/dev/null || return 1
  local result
  result=$(plan "$app" 2>/dev/null) || true
  jq -e '[.steps[],.blockers[]] | any(.name == "web")' <<<"$result" >/dev/null || return 1
  apply "$app" --overwrite service/web >/dev/null || return 1
  cli service show web | jq -e '.spec.workload.config.replicas == 3' >/dev/null || return 1
  printf 'edited_service=web replicas=2'
}
assert_interrupted() {
  local add=$scratch/add.json pid count=0 after
  jq '.services.api as $api | reduce range(0;8) as $i (. ; .services["cut-" + ($i | tostring)] = ($api | .replicas=1))' "$app" >"$add" || return
  # Use a direct child PID so the signal reaches the CLI process itself.
  "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" --output table \
    stack --organisation "$org" --project "$project" apply "$add" --yes >"$scratch/interrupted" 2>&1 &
  pid=$!
  for attempt in {1..600}; do
    if grep -Eq '^Created service .*cut-' "$scratch/interrupted"; then break; fi
    if ! kill -0 "$pid" 2>/dev/null; then
      wait "$pid" || true; return 1
    fi
    sleep .05
  done
  kill -KILL "$pid" 2>/dev/null || return 1
  wait "$pid" 2>/dev/null || true
  ((attempt < 600)) || return 1
  count=$(retry_read cli service list | jq -er '[.items[] | select(.spec.name | startswith("cut-"))] | length') || return
  ((count > 0 && count < 8)) || return 1
  apply "$add" >/dev/null || return 1
  after=$(retry_read cli service list | jq -er '[.items[] | select(.spec.name | startswith("cut-"))] | length') || return
  [[ $after == 8 ]] || return 1
  apply "$app" >/dev/null || return 1
  printf 'created_before_kill=%s created_after_resume=%s' "$count" "$after"
}
without_volume=$scratch/no-volume.json
retain_volume() {
  jq 'del(.volumes,.services.worker.containers.worker.volumes)' "$app" >"$without_volume" || return
  apply "$without_volume" >/dev/null && [[ $(volume_count) == 1 ]] || return 1
  printf 'volumes=1'
}
delete_volume() {
  apply "$without_volume" --delete-volume notes >/dev/null || return 1
  local result
  for ((tries = 0; tries < 45; tries++)); do
    result=$(volume_count) || return
    if [[ $result == 0 ]]; then
      printf 'volumes=0'; return
    fi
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
  local result=0
  jq '.stack = "env-secret" | .services = {"env-secret": .services.worker} |
    del(.volumes, .services["env-secret"].containers.worker.volumes)' "$app" >"$scratch/file-secret-stack.json" || return
  plan "$scratch/file-secret-stack.json" | jq -e '.state == "ready"' >/dev/null || return 1
  jq '.services["env-secret"].containers.worker.secrets = [{name:"lab-secret",environmentVariable:"LAB_SECRET"}]' \
    "$scratch/file-secret-stack.json" >"$scratch/env-secret-stack.json" || return
  plan "$scratch/env-secret-stack.json" >"$scratch/env-stack-output" 2>"$scratch/env-stack-error" || result=$?
  [[ $result == 2 && $(error_code <"$scratch/env-stack-error") == invalid_stack_file ]] || return 1
  jq -e 'any(.problems[]; .message | endswith("each item of \"secrets\" must be a single value"))' \
    "$scratch/env-stack-error" >/dev/null || return 1
  # shellcheck disable=SC2016 # Expanded inside the service.
  local script='mkdir -p /tmp/www; printf "%s" "$LAB_SECRET" | sha256sum | cut -d" " -f1 >/tmp/www/hash; exec httpd -f -p 8080 -h /tmp/www'
  jq -cn --arg script "$script" --arg id "$secret_id" --arg digest "${CVL_IMAGE##*@}" '
    {schemaVersion:1,name:"env-secret",workload:{kind:"service",config:{architecture:"x86_64",replicas:1,containers:[{
      name:"web",image:{registry:"registry.example.com:5000",repository:"lab/acceptance",digest:$digest},
      resources:{cpuMillicores:100,memoryBytes:33554432,diskBytes:0,gpuMemoryBytes:0},
      command:["/bin/sh","-ec"],args:[$script],ports:[{name:"http",port:8080,clients:true}],
      restartPolicy:"always",volumes:[],secrets:[{id:$id,environmentVariable:"LAB_SECRET"}]}]}}}' >"$scratch/env.json" || return
  cli service create --spec "$scratch/env.json" >/dev/null && connect env-secret && wait_for 80 check_hash "$(secret_hash "$scratch/old")" || return 1
  printf 'file_secret_plans=1 environment_secret_stack_refusals=1 matching_hashes=1'
}
volume_value=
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
  local before after
  before=$(cli service show worker | jq -er .generation) || return
  jq '.services.worker.containers.worker.environment = {REHEARSAL_REVISION:"2"}' "$app" >"$scratch/new.json" || return
  apply "$scratch/new.json" >/dev/null || return
  after=$(cli service show worker | jq -er .generation) || return
  ((after > before)) && wait_for 120 replicas_ready worker 1 && wait_for 90 match_value || return 1
  printf 'generation_before=%d generation_after=%d matched_bytes=%d' "$before" "$after" "${#volume_value}"
}
volume_reboot() {
  local node address before after
  node=$(cli service show worker | jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId') || return
  address=$(awk -v node="$node" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")
  [[ -n $address ]] || return 1
  before=$("$CVL_SSH" "$address" cat /proc/sys/kernel/random/boot_id) || return
  "$CVL_SSH" "$address" sudo -n systemctl reboot || true
  for ((attempt = 0; attempt < 90; attempt++)); do
    after=$("$CVL_SSH" "$address" cat /proc/sys/kernel/random/boot_id 2>/dev/null) || true
    if [[ -n $after && $after != "$before" ]]; then break; fi
    sleep 2
  done
  [[ -n $after && $after != "$before" ]] && wait_for 120 replicas_ready worker 1 && wait_for 90 match_value || return 1
  cli service show worker | jq -e --arg node "$node" 'any(.replicaSteps[]; .remotePlacement.state == "placed" and .remotePlacement.nodeId == $node)' >/dev/null || return
  printf 'reboots=1 matched_bytes=%d' "${#volume_value}"
}
replace_secret() {
  local version
  wait_for 80 check_hash "$(secret_hash "$scratch/old")" || return 1
  make_secret "$scratch/new" || return
  version=$(cli secret show "$secret_id" | jq -er .version) || return
  cli secret replace "$secret_id" --version "$version" --file "$scratch/new" >/dev/null || return 1
  restart_worker && wait_for 80 check_hash "$(secret_hash "$scratch/new")" || return 1
  printf 'matching_hashes=2'
}
control_secrets_keys() {
  "$CVL_SSH" "$1" sudo -n bash -c "$2" bash "$3" /var/lib/canaveral-core/service-secrets-wrapping-key
}
installed_key_fingerprint() {
  local probe=$1 address observed fingerprint=
  shift
  for address; do
    observed=$(control_secrets_keys "$address" "$probe" current </dev/null) || return
    [[ $observed =~ ^[0-9a-f]{64}$ && (-z $fingerprint || $fingerprint == "$observed") ]] || return 1
    fingerprint=$observed
  done
  printf '%s\n' "$fingerprint"
}
secrets_key_retired() {
  api --output json installation replace-secrets-key --status |
    jq -e --arg request "$1" --argjson voters "$2" '
      .request == $request and .state == "complete" and .oldKeyRetired == true and
      .retirementScope == "every_voter" and (.readyNodes | length) == $voters and
      .waitingNodes == [] and .reentry == []' >/dev/null
}
# The items to enter again name secrets and projects, so only their number is shown.
diagnose_key_replacement() {
  api --output json installation replace-secrets-key --status | jq -r '
    "key replacement \(.state), old key retired \(.oldKeyRetired), scope \(.retirementScope), remaining \(.remaining), " +
    "reason \(.reason // "none") on \(.reasonNode.name // .reasonNode // "no node"), " +
    "waiting nodes \(.waitingNodes | length), ready nodes \(.readyNodes | length), to enter again \(.reentry | length)"' >&2 || true
}
rotate_secrets_key() {
  local probe previous request before expected address
  local -a addresses controls
  # The lab enrols the first three addresses as control voters.
  read -r -a addresses <<<"$CVL_NODES" || return
  controls=("${addresses[@]:0:3}")
  [[ ${#controls[@]} == 3 ]] || return 1
  probe=$(cat "$here/secrets-key-files.sh") || return
  previous=$(wait_for 30 installed_key_fingerprint "$probe" "${controls[@]}") || return
  request=$(api --output json installation replace-secrets-key | jq -er '.request | strings') || return
  wait_for 80 secrets_key_retired "$request" "${#controls[@]}" || return
  expected=$(secret_hash "$scratch/new") && wait_for 30 worker_run >/dev/null && before=$(worker_run) &&
    restart_worker && wait_for 80 worker_replaced "$before" && wait_for 80 check_hash "$expected" || return 1
  for address in "${controls[@]}"; do
    if ! control_secrets_keys "$address" "$probe" retired <<<"$previous"; then
      printf 'could not confirm secrets key retirement on %s\n' "$address" >&2
      return 1
    fi
  done
  printf 'retired_on_controls=%d matching_hashes_after_rotation=1' "${#controls[@]}"
}
scan() {
  local where=$1 address
  for address in $CVL_NODES; do
    "$CVL_SSH" "$address" sudo -n bash -euc '
      where=$1; pattern=$(mktemp /dev/shm/cvl-acceptance-pattern.XXXXXXXX)
      probe_pid=
      trap '\''if [[ -n $probe_pid ]]; then kill "$probe_pid" 2>/dev/null || true; wait "$probe_pid" 2>/dev/null || true; fi
        rm -f -- "$pattern" "$pattern.data"'\'' EXIT
      cat >"$pattern"
      [[ -s $pattern ]]
      control=cvl-acceptance-scan-$(cat /proc/sys/kernel/random/uuid)
      if [[ $where == ps || $where == proc ]]; then
        (exec -a "$control" sleep 30) &
        probe_pid=$!
        for attempt in {1..20}; do
          if grep -azFxq -- "$control" "/proc/$probe_pid/cmdline"; then break; fi
          sleep .05
        done
      fi
      case "$where" in
        ps) ps axww -o args= >"$pattern.data" ;;
        proc)
          cat /proc/1/cmdline >"$pattern.data"
          [[ -s $pattern.data ]]
          for file in /proc/[0-9]*/cmdline; do
            if ! cat "$file" >>"$pattern.data" 2>/dev/null; then
              [[ ! -e $file ]] || exit 1
            fi
            printf "\n" >>"$pattern.data"
          done ;;
        logs)
          logger -- "$control"
          journalctl --sync
          journalctl --no-pager -o cat >"$pattern.data" ;;
        *) exit 2 ;;
      esac
      grep -aFq -- "$control" "$pattern.data" || { echo "scan control marker missing from $where" >&2; exit 1; }
      result=0
      grep -aFq -f "$pattern" "$pattern.data" || result=$?
      [[ $result == 1 ]]
    ' bash "$where" <"$scratch/pattern" >/dev/null || return 1
  done
  printf 'nodes=6 positive_controls=6 secret_matches=0'
}
scan_disk() {
  local script address code result=0 nodes=0
  script=$(cat "$here/scan-disk.sh") || return
  for address in $CVL_NODES; do
    nodes=$((nodes + 1))
    code=0
    "$CVL_SSH" "$address" sudo -n bash -euc '
      probe=$(mktemp /etc/canaveral-core/.cvl-acceptance-probe.XXXXXXXX)
      trap '\''rm -f -- "$probe" "$probe.result"'\'' EXIT
      control=cvl-acceptance-scan-$(cat /proc/sys/kernel/random/uuid)
      printf "%s\n" "$control" >"$probe"
      code=0
      bash -c "$1" bash /etc/canaveral-core <<<"$control" >"$probe.result" || code=$?
      if [[ $code != 3 ]] || ! grep -Fxq -- "match path=$probe" "$probe.result"; then
        rm -f -- "$probe.result"
        echo "disk scan control marker missing" >&2
        exit 1
      fi
      rm -f -- "$probe.result" "$probe"
      bash -c "$1"
    ' bash "$script" <"$scratch/pattern" >"$scratch/disk-result" || code=$?
    sed "s/^/node=$address /" "$scratch/disk-result"
    if ((code != 0)); then
      result=1
      if [[ ! -s $scratch/disk-result ]]; then
        printf 'node=%s scan_error exit=%d\n' "$address" "$code"
      fi
    elif ! grep -Eq '^files_scanned=[1-9][0-9]* nsfs_skipped=[0-9]+$' "$scratch/disk-result"; then
      result=1
      printf 'node=%s scan_error no files read\n' "$address"
    fi
  done
  ((result == 0)) && printf 'nodes=%d positive_controls=%d secret_matches=0' "$nodes" "$nodes"
}
scan_api() {
  local result marker
  marker=cvl-acceptance-scan-$(cat /proc/sys/kernel/random/uuid) || return
  printf '%s\n' 'acceptance scan positive control' >"$scratch/scan-control" || return
  cli secret create "$marker" --file "$scratch/scan-control" >/dev/null || return
  { cli secret list && cli secret show "$secret_id" && cli service list && cli service show worker && cli service logs worker && api --output json node list; } >"$scratch/api" || return
  grep -aFq -- "$marker" "$scratch/api" || return 1
  result=0
  grep -aFq -f "$scratch/pattern" "$scratch/api" || result=$?
  [[ $result == 1 ]] || return 1
  printf 'api_reads=6 positive_controls=1 secret_matches=0'
}
if [[ $group == [D-M] ]]; then
  # shellcheck source=/dev/null
  source "$here/group-$group.sh"
  scenario
  exit "$status"
fi
make_stack
case "$group" in
  A)
    step='create the file-delivered secret'
    create_secret
    check 'plan before mutation' assert_plan || true
    if check 'apply web, API, worker, volume, file secret, internet and private port' assert_apply; then
      check 'apply again makes no changes' assert_no_change "$app" || true
      check 'hand edit appears in plan' assert_hand_edit || true
      check 'resume a killed partial apply' assert_interrupted || true
      if check 'omitted volume is retained' retain_volume; then
        check 'explicit volume deletion' delete_volume || true
      else
        skip_check 'explicit volume deletion' 'volume retention was not established'
      fi
      check 'export reapplies without changes' export_stack || true
    else
      for name in 'apply again makes no changes' 'hand edit appears in plan' 'resume a killed partial apply' \
        'omitted volume is retained' 'explicit volume deletion' 'export reapplies without changes'; do
        skip_check "$name" 'initial apply did not establish the stack'
      done
    fi
    check 'environment secret on a separate service' env_secret || true
    ;;
  B)
    step='apply the volume service'
    make_secret "$scratch/canary"
    volume_value=$(cat "$scratch/canary")
    apply "$app" >/dev/null
    wait_for 150 replicas_ready worker 1
    step='connect to the volume service and verify the canary'
    connect worker
    wait_for 90 visit "/cgi-bin/value?write=$volume_value" >/dev/null
    wait_for 90 match_value
    check 'data after container restart' volume_restart || true
    check 'data after service update' volume_version || true
    check 'data after node reboot' volume_reboot || true
    ;;
  C)
    step='create the file-delivered secret'
    create_secret
    step='apply and wait for the secret reader'
    apply "$app" >/dev/null
    if ! wait_for 150 replicas_ready worker 1; then
      check 'replacement read after restart' false || true
      skip_check 'key replacement keeps the secret usable and retires the old key' 'the secret reader never reached ready'
      for location in ps 'proc cmdline' logs 'API responses' 'node state on disk'; do
        skip_check "absence from $location" 'the secret reader never reached ready'
      done
      exit "$status"
    fi
    step='connect to the secret reader'
    connect worker
    if check 'replacement read after restart' replace_secret; then
      check 'key replacement keeps the secret usable and retires the old key' rotate_secrets_key || true
    else
      skip_check 'key replacement keeps the secret usable and retires the old key' 'the replacement value was not confirmed'
    fi
    step='prepare the private scan patterns'
    {
      for secret in "$scratch/old" "$scratch/new"; do
        [[ -s $secret ]] || continue
        cat "$secret"
        echo
        base64 -w0 "$secret"
        echo
      done
    } >"$scratch/pattern"
    check 'absence from ps' scan ps || true
    check 'absence from proc cmdline' scan proc || true
    check 'absence from logs' scan logs || true
    check 'absence from API responses' scan_api || true
    check 'absence from node state on disk' scan_disk || true
    ;;
esac
exit "$status"
