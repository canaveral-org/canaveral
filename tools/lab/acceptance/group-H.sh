#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
upgrade_line() { grep -Fq -- "$1" "$scratch/upgrade.log"; }
start_upgrade() {
  : >"$scratch/upgrade.log"
  "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" --output json \
    node upgrade --to "$next_version" --state-format "$format" >"$scratch/upgrade.json" 2>"$scratch/upgrade.log" &
  updater=$!
  record_updater=$updater
}
upgrade_stop() {
  kill "$updater" 2>/dev/null || true
  wait "$updater" 2>/dev/null || true
  record_updater=
}
install_ready() { upgrade_line "\"${names[$1]}\" can go down."; }
active() { "$CVL_SSH" "$1" sudo -n systemctl is-active --quiet canaveral-core.service; }
version_is() {
  api --output json node maintenance | jq -e --arg id "$1" --arg v "$2" '
    any(.items[]; .nodeId==$id and .software.daemon.version==$v and ((.host|not) or .software.executor.version==$v))' >/dev/null
}
cluster_answers() { api --output json node maintenance >/dev/null 2>&1; }
paused_then_back() {
  local slot=$1 reason=$2
  "$CVL_SSH" "${addresses[slot]}" sudo -n systemctl stop canaveral-core.service >/dev/null || return 1
  if ((slot >= 3)); then
    "$CVL_SSH" "${addresses[slot]}" sudo -n systemctl stop canaveral-executor.service </dev/null || return
  fi
  # Without its leader the cluster answers nothing for a moment, and the command
  # then ends at once with that error. Start it when there is an answer.
  local outcome=0 silent=$SECONDS
  wait_for 30 cluster_answers || outcome=1
  silent=$((SECONDS - silent))
  start_upgrade
  wait_for 80 upgrade_line "$reason" || outcome=1
  "$CVL_SSH" "${addresses[slot]}" sudo -n systemctl start canaveral-core.service >/dev/null || outcome=1
  if ((slot >= 3)); then
    "$CVL_SSH" "${addresses[slot]}" sudo -n systemctl start canaveral-executor.service </dev/null || outcome=1
  fi
  wait_for_control 60 || outcome=1
  wait_for 90 install_ready 0 || outcome=1
  local ended=0
  kill -0 "$updater" 2>/dev/null || ended=1
  upgrade_stop
  if ((outcome != 0 || ended != 0)); then
    cat "$scratch/upgrade.log" >&2
    printf 'the update command had ended by itself: %d\n' "$ended" >&2
    return 1
  fi
  printf 'pause_observed=1 resumed=1 seconds_without_answer=%d' "$silent"
}
installer() { "$CVL_SSH" "${addresses[$1]}" sudo -n /opt/cvl-acceptance/canaverald-next install; }
rollback() {
  local old=$1 first=${addresses[0]} installer_exit=0 attempted=0
  "$CVL_SSH" "$first" sudo -n bash -euc '
    dir=/etc/systemd/system/service.d
    install -d "$dir"
    cat >"$dir/95-acceptance-fault.conf"
    systemctl daemon-reload
  ' <<'SYSTEMD' || return 1
[Service]
ExecStartPre=/bin/sh -ec 'test "$1" != canaveral-core.service || ! cmp -s /usr/lib/canaveral-core/canaverald /opt/cvl-acceptance/canaverald-next' sh %n
SYSTEMD
  start_upgrade
  if wait_for 50 install_ready 0; then
    attempted=1
    installer 0 >"$scratch/rollback.log" 2>&1 || installer_exit=$?
  fi
  "$CVL_SSH" "$first" sudo -n rm -f /etc/systemd/system/service.d/95-acceptance-fault.conf || return 1
  "$CVL_SSH" "$first" sudo -n systemctl daemon-reload || return 1
  upgrade_stop
  ((attempted == 1 && installer_exit != 0)) && grep -iq 'the previous service was restored' "$scratch/rollback.log" || return 1
  wait_for_control 60 || return
  local slot
  for slot in 0 1 2 3 4 5; do wait_for 35 version_is "${nodes[slot]}" "$old" || return 1; done
  printf 'installer_exit=%d rolled_back_nodes=1 nodes_on_old_version=6' "$installer_exit"
}
nodes_on_new() {
  retry_read api --output json node maintenance |
    jq -er --arg version "$next_version" '[.items[] | select(.software.daemon.version == $version)] | length'
}
set_budget() {
  local id=$1 file=$2 version
  version=$(api --output json node show "$id" | jq -er .version) || return
  api --output json node update "$id" --version "$version" --budgets-file "$file" >/dev/null
}
capacity_block() {
  local slot charged
  for slot in 4 5; do
    api --output json node show "${nodes[slot]}" | jq -e '.cluster.budgets' >"$scratch/budget-$slot" || return
    charged=$(api --output json node usage "${nodes[slot]}" | jq -ce .permanent.reserved) || return
    jq --argjson charged "$charged" '.permanent=$charged' "$scratch/budget-$slot" >"$scratch/blocked-$slot" || return
    set_budget "${nodes[slot]}" "$scratch/blocked-$slot" || return
  done
}
capacity_pause() {
  local slot outcome=0
  wait_for 80 upgrade_line 'no other machine has room for' || outcome=1
  for slot in 4 5; do set_budget "${nodes[slot]}" "$scratch/budget-$slot" || outcome=1; done
  wait_for 90 install_ready 3 || outcome=1
  ((outcome == 0)) && printf 'pause_observed=1 resumed=1'
}
probe_limit() {
  local slot=$1 limit=$2 gate result=0
  local port=$((19451 + slot))
  "$CVL_SSH" "${addresses[slot]}" --forward "$port" "$CVL_PORT" >"$scratch/limit-tunnel.log" 2>&1 &
  gate=$!
  sleep 2
  node "$here/limit.mjs" "$port" "$limit" || result=$?
  kill "$gate" 2>/dev/null || true
  wait "$gate" 2>/dev/null || true
  return "$result"
}
defaults_reached() {
  probe_limit 0 8 >/dev/null && probe_limit 2 8 >/dev/null || return 1
  printf 'nodes=2 effective_connections=8'
}
setting_is() {
  local value=$1 source=$2 key=$3
  shift 3
  retry_read api --output json settings show "$key" "$@" |
    jq -e --argjson value "$value" --arg source "$source" '.value == $value and .source == $source' >/dev/null
}
# Before the update nothing but three choices is stored, one of them the same as
# the old default. The second project and machine chose nothing.
choose_settings() {
  other_project=$(api --output json project --organisation "$org" create upgrade-defaults | jq -er .id) &&
    same_project=$(api --output json project --organisation "$org" create upgrade-chosen | jq -er .id) &&
    api --output json settings set paused_microvm.retention 14 --organisation "$org" --project "$same_project" >/dev/null &&
    api --output json settings set paused_microvm.retention 9 --organisation "$org" --project "$project" >/dev/null &&
    api --output json settings set paused_microvm.disk_budget 30 --node "${nodes[4]}" >/dev/null &&
    settings_are 14 20
}
settings_are() {
  setting_is "$1" default paused_microvm.retention &&
    setting_is "$1" default paused_microvm.retention --organisation "$org" --project "$other_project" &&
    setting_is "$2" default paused_microvm.disk_budget --node "${nodes[5]}" &&
    setting_is 9 project paused_microvm.retention --organisation "$org" --project "$project" &&
    setting_is 14 project paused_microvm.retention --organisation "$org" --project "$same_project" &&
    setting_is 30 machine paused_microvm.disk_budget --node "${nodes[4]}"
}
registry_defaults() {
  settings_are 21 25 || return 1
  printf 'new_defaults=3 chosen_values_kept=3'
}
record_rollout() {
  local count
  count=$(nodes_on_new) || return
  printf 'updated_nodes=%d ' "$count"
  continuous_requests "$scratch/requests" "$rollout_at" "$(date +%s%3N)" && ((count == 6))
}
resume_upgrade() {
  kill -0 "$updater" 2>/dev/null && upgrade_stop || return 1
  start_upgrade
  wait_for 80 install_ready 3 || return 1
  printf 'stops=1 resumes=1'
}
scenario() {
  local build=$RUNNER_TEMP/cvl-upgrade-build binary slot old installed_count maintenance id address rollout_at
  step='read the upgrade build and prepare the traffic service'
  binary=$build/canaverald-next
  [[ -f $binary ]]
  next_version=$(cat "$build/version")
  format=$("$CVL_SSH" "$(awk 'NR == 1 {print $1}' "$CVL_TEST_TMP/nodes.tsv")" /usr/lib/canaveral-core/canaverald --state-format-version | sed -n 's/.*schema=\([0-9][0-9]*\).*/\1/p')
  [[ -n $format ]]
  jq -cn --arg image "$CVL_IMAGE" --arg script "$app_start" '{stack:"upgrade",services:{web:{architecture:"x86_64",replicas:3,
    containers:{web:{image:$image,memory:"32MiB",cpu:"0.2",command:["/bin/sh","-ec"],args:[$script],ports:{http:8080},clients:["http"]}}}}}' >"$app"
  apply "$app" >/dev/null
  wait_for 150 replicas_ready web 3
  connect web
  wait_for 40 visit / >/dev/null
  step='stage the new binary in upgrade order'
  maintenance=$(retry_read api --output json node maintenance)
  jq -e '(.items | length) == 6 and ([.items[].control] == [true,true,true,false,false,false])' <<<"$maintenance" >/dev/null
  for slot in 0 1 2 3 4 5; do
    id=$(jq -er --argjson slot "$slot" '.items[$slot].nodeId' <<<"$maintenance")
    address=$(awk -v node="$id" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")
    [[ -n $address ]]
    addresses[slot]=$address
    nodes[slot]=$id
    names[slot]=$(jq -er --argjson slot "$slot" '.items[$slot].name' <<<"$maintenance")
    "$CVL_SSH" "$address" sudo -n tee /opt/cvl-acceptance/canaverald-next <"$binary" >/dev/null
    "$CVL_SSH" "$address" sudo -n chmod 0755 /opt/cvl-acceptance/canaverald-next
  done
  step='choose settings before the update'
  choose_settings
  # The installer accepts shared service defaults and owns its unit/config.
  "$CVL_SSH" "${addresses[1]}" sudo -n bash -euc '
    dir=/etc/systemd/system/service.d
    install -d "$dir"
    printf "[Service]\nEnvironment=CANAVERAL_CORE_MAX_CONNECTIONS=16\nEnvironment=CANAVERAL_CORE_MAX_WATCH_STREAMS=16\n" >"$dir/90-acceptance-choice.conf"
    systemctl daemon-reload
    systemctl restart canaveral-core.service
  '
  wait_for_control 60
  old=$(retry_read api --output json node maintenance | jq -er --arg id "${nodes[0]}" '.items[] | select(.nodeId==$id) | .software.daemon.version')
  traffic() {
    while :; do
      if [[ $(visit /) == acceptance ]]; then printf '%s 1\n' "$(date +%s%3N)"; else printf '%s 0\n' "$(date +%s%3N)"; fi
      sleep .25
    done
  }
  traffic >"$scratch/requests" &
  record_visitor=$!
  check 'missing node pause and resume' paused_then_back 5 "\"${names[5]}\" does not report" || true
  check 'majority at risk pause and resume' paused_then_back 2 'too few control machines' || true
  check 'first installation fails and rolls back' rollback "$old" || true
  step='limit spare capacity before the first host upgrade'
  capacity_block
  # The minutes before this would hide failures of the update itself.
  rollout_at=$(date +%s%3N)
  start_upgrade
  for slot in 0 1 2; do
    step="upgrade control node $((slot + 1))"
    wait_for 90 install_ready "$slot"
    installed_count=$(nodes_on_new)
    [[ $installed_count == "$slot" ]]
    installer "$slot" >"$scratch/install-$slot.log" 2>&1
    wait_for_control 60
    wait_for 80 version_is "${nodes[slot]}" "$next_version"
  done
  check 'insufficient capacity pause and resume' capacity_pause || true
  check 'stop and resume' resume_upgrade || true
  for slot in 3 4 5; do
    step="upgrade container host $((slot - 2))"
    wait_for 90 install_ready "$slot"
    installed_count=$(nodes_on_new)
    [[ $installed_count == "$slot" ]]
    installer "$slot" >"$scratch/install-$slot.log" 2>&1
    wait_for_control 60
    wait_for 80 version_is "${nodes[slot]}" "$next_version"
  done
  step='wait for the upgrade to finish'
  wait_for 90 upgrade_line 'Every machine runs'
  check 'one node at a time with continuous requests' record_rollout || true
  check 'chosen setting survives' probe_limit 1 16 || true
  check 'new default reaches unconfigured nodes' defaults_reached || true
  check 'new setting defaults reach only who chose nothing' registry_defaults || true
}
