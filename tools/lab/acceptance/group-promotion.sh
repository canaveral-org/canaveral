#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
operator_cli() { api --output json "$@"; }
request() {
  local file=$scratch/member-request.json
  tee "$file" >/dev/null
  operator_cli "$@" "$file"
}
retry() { wait_for "$@"; }
# shellcheck source=/dev/null
source "$here/membership.sh"
runtime_present() {
  "$CVL_SSH" "$host" sudo -n systemctl is-active --quiet canaveral-executor.service &&
    "$CVL_SSH" "$host" sudo -n jq -e '.deployment.runtime == "containers"' /var/lib/.canaveral-core-install.json >/dev/null
}
promote() {
  local old version request_body current target promoted
  old=$(operator_cli node show "$id") || return
  version=$(jq -er .version <<<"$old") || return
  jq '.cluster.roles | .control=true' <<<"$old" | request node update "$id" --version "$version" --roles-file >/dev/null || return 1
  request_body=$("$CVL_SSH" "$host" sudo -n -u canaveral-core /usr/lib/canaveral-core/canaverald --output json \
    control-request --system --replication-address "$host:7101" --enrolment-address "$host:7444") || return
  membership "$request_body" || return 1
  "$CVL_SSH" "$host" sudo -n /opt/cvl-acceptance/canaverald install >/dev/null || return 1
  runtime_present || return 1
  ready_learner() { control_set | jq -e --arg id "$id" 'any(.progress[]; .nodeId==$id and .promotionBlocker==null)' >/dev/null; }
  wait_for 70 ready_learner || return 1
  current=$(control_set) || return
  target=$(jq -ce --arg id "$id" '.current.voterSets[0]+[$id]' <<<"$current") || return
  membership "$(jq -cn --argjson voters "$target" '{Transition:{voters:$voters,departing:{}}}')" || return 1
  promoted=$(control_set | jq -e --arg id "$id" 'any(.current.voterSets[]; index($id) != null)') || return 1
  [[ $promoted == true ]] && runtime_present || return 1
  printf 'promoted_container_voters=1'
}
promotion_upgrade() {
  local binary=$RUNNER_TEMP/cvl-upgrade-build/canaverald-next
  "$CVL_SSH" "$host" sudo -n tee /opt/cvl-acceptance/canaverald-next <"$binary" >/dev/null &&
    "$CVL_SSH" "$host" sudo -n chmod 0755 /opt/cvl-acceptance/canaverald-next &&
    "$CVL_SSH" "$host" sudo -n /opt/cvl-acceptance/canaverald-next install >/dev/null &&
    wait_for 60 runtime_present || return 1
  control_set | jq -e --arg id "$id" 'any(.current.voterSets[]; index($id) != null)' >/dev/null || return 1
  printf 'container_roles_retained=1 control_roles_retained=1'
}
scenario() {
  read -r host id < <(awk 'NR == 4 {print $1, $2}' "$CVL_TEST_TMP/nodes.tsv")
  runtime_present
  if check 'host becomes a control voter and keeps containers' promote; then
    check 'promoted host keeps both roles after installer upgrade' promotion_upgrade || true
  fi
}
