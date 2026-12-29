#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
operator_cli() { api --output json "$@"; }
request() {
  local file=$scratch/member-request.json
  tee "$file" >/dev/null || return
  operator_cli "$@" "$file"
}
retry() { wait_for "$@"; }
# shellcheck source=/dev/null
source "$here/membership.sh"
member_request() (
  local operation=$1 body=$2 control leader address port=$((CVL_PORT + 73)) gate
  control=$(settled_control_term) || return 1
  leader=$(jq -er '.[0]' <<<"$control") || return
  address=$(awk -v node="$leader" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return
  [[ -n $address ]] || return 1
  "$CVL_SSH" "$address" --forward "$port" "$CVL_PORT" >"$scratch/membership-tunnel.log" 2>&1 &
  gate=$!
  trap 'kill "$gate" 2>/dev/null || true; wait "$gate" 2>/dev/null || true' EXIT
  wait_for 10 bash -c 'exec 3<>/dev/tcp/127.0.0.1/"$1"' bash "$port" || return
  CVL_PORT=$port request --operation-id "$operation" node membership <<<"$body"
)
runtime_present() {
  "$CVL_SSH" "$host" sudo -n systemctl is-active --quiet canaveral-executor.service </dev/null &&
    "$CVL_SSH" "$host" sudo -n jq -e '.deployment.runtime == "containers"' /var/lib/.canaveral-core-install.json >/dev/null
}
promote() {
  local old version request_body current target promoted transition
  old=$(operator_cli node show "$id") || return
  version=$(jq -er .version <<<"$old") || return
  jq '.cluster.roles | .control=true' <<<"$old" | request node update "$id" --version "$version" --roles-file >/dev/null || return 1
  # control-request takes the daemon state lock.
  "$CVL_SSH" "$host" sudo -n systemctl stop canaveral-core.service </dev/null || return
  if ! request_body=$("$CVL_SSH" "$host" sudo -n -u canaveral-core /usr/lib/canaveral-core/canaverald --output json \
    control-request --system --replication-address "$host:7101" --enrolment-address "$host:7444" </dev/null); then
    "$CVL_SSH" "$host" sudo -n systemctl start canaveral-core.service </dev/null
    return 1
  fi
  membership "$request_body" || return 1
  wait_for_control 60 || return 1
  printf 'starting the installed host after learner admission\n' >&2
  "$CVL_SSH" "$host" sudo -n /opt/cvl-acceptance/canaverald install >/dev/null || return 1
  "$CVL_SSH" "$host" sudo -n systemctl start canaveral-core.service </dev/null || return
  wait_for_control 60 && wait_for 60 runtime_present || return 1
  ready_learner() { control_set | jq -e --arg id "$id" 'any(.progress[]; .nodeId==$id and .promotionBlocker==null)' >/dev/null; }
  wait_for 70 ready_learner || return 1
  current=$(retry_read control_set) || return
  target=$(jq -ce --arg id "$id" '.current.voterSets[0]+[$id]' <<<"$current") || return
  transition=$(jq -cn --argjson voters "$target" '{Transition:{voters:$voters,departing:{}}}') || return
  membership "$transition" || return
  wait_for_control 60 || return
  promoted=$(retry_read control_set | jq -e --arg id "$id" 'any(.current.voterSets[]; index($id) != null)') || return 1
  [[ $promoted == true ]] && runtime_present && wait_for 150 promotion_page || return 1
  printf 'promoted_container_voters=1'
}
promotion_upgrade() {
  local binary=$RUNNER_TEMP/cvl-upgrade-build/canaverald-next
  "$CVL_SSH" "$host" sudo -n tee /opt/cvl-acceptance/canaverald-next <"$binary" >/dev/null &&
    "$CVL_SSH" "$host" sudo -n chmod 0755 /opt/cvl-acceptance/canaverald-next &&
    "$CVL_SSH" "$host" sudo -n /opt/cvl-acceptance/canaverald-next install >/dev/null &&
    wait_for_control 60 && wait_for 60 runtime_present || return 1
  retry_read control_set | jq -e --arg id "$id" 'any(.current.voterSets[]; index($id) != null)' >/dev/null &&
    wait_for 150 promotion_page || return 1
  printf 'container_roles_retained=1 control_roles_retained=1'
}
promotion_page() { [[ $(visit /) == acceptance ]]; }
scenario() {
  step='apply a workload and identify its installed container host'
  jq -cn --arg image "$CVL_IMAGE" --arg web "$app_start" '{stack:"promotion",services:{web:{
    architecture:"x86_64",containers:{web:{image:$image,memory:"32MiB",command:["/bin/sh","-ec"],
    args:[$web],ports:{http:8080},clients:["http"]}}}}}' >"$app"
  apply "$app" >/dev/null
  wait_for 150 replicas_ready web 1
  id=$(cli service show web | jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId')
  host=$(awk -v node="$id" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")
  [[ -n $host ]]
  runtime_present
  connect web
  wait_for 90 promotion_page
  if check 'host becomes a control voter and keeps containers' promote; then
    check 'promoted host keeps both roles after installer upgrade' promotion_upgrade || true
  else
    skip_check 'promoted host keeps both roles after installer upgrade' 'the host did not become a control voter'
  fi
}
