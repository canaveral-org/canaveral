#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
now_ms() { date +%s%3N; }
watch_requests() {
  while :; do
    local at result=0
    at=$(now_ms)
    if [[ $(visit /) == acceptance ]]; then result=1; fi
    printf '%s %s\n' "$at" "$result"
    sleep .25
  done
}
placed_on() {
  cli service show "$1" | jq -e --arg node "$2" 'any(.replicaSteps[]; .remotePlacement.nodeId == $node)' >/dev/null
}
recovered() {
  replicas_ready high 3 && replicas_ready low 3 &&
    ! placed_on high "$lost_node" && ! placed_on low "$lost_node"
}
no_running_tasks() {
  "$CVL_SSH" "$lost_address" sudo -n bash -euc '
    ctr=$(find /var/lib/canaveral-containers -name ctr -type f | head -1)
    [[ -x $ctr ]]
    ctl=("$ctr" --address /run/canaveral-containerd/containerd.sock)
    all=$("${ctl[@]}" namespaces list -q)
    for ns in $all; do
      tasks=$("${ctl[@]}" -n "$ns" tasks list -q)
      [[ -z $tasks ]] || exit 1
    done
  '
}
scenario() {
  : "${CVL_POWER:?}"
  local high low levels highest lowest now version seen_high=0 seen_low=0
  local remove_at restored=0 power_at end_at attempt high_was_lost low_was_lost
  jq -cn --arg image "$CVL_IMAGE" --arg program "$app_start" '
    {stack:"loss",services:(["high","low"]|map({key:.,value:{architecture:"x86_64",replicas:3,containers:{
      web:{image:$image,memory:"32MiB",command:["/bin/sh","-ec"],args:[$program],ports:{http:8080},clients:["http"]}}}})|from_entries)}' >"$app"
  apply "$app" >/dev/null
  high=$(cli service show high | jq -er .id)
  low=$(cli service show low | jq -er .id)
  levels=$(api --output json priority show)
  highest=$(jq -er '.levels[0].id' <<<"$levels")
  lowest=$(jq -er '.levels[-1].id' <<<"$levels")
  [[ $highest != "$lowest" ]]
  api --output json priority maximum --organisation "$org" --project "$project" --level "$highest" >/dev/null
  for setting in "$high:$highest" "$low:$lowest"; do
    api --output json priority set --organisation "$org" --project "$project" --app "${setting%:*}" --level "${setting##*:}" >/dev/null
  done
  wait_for 80 replicas_ready high 3
  wait_for 80 replicas_ready low 3
  read -r lost_address lost_node < <(awk 'NR == 4 {print $1, $2}' "$CVL_TEST_TMP/nodes.tsv")
  high_was_lost=$(cli service show high | jq -er --arg n "$lost_node" '[.replicaSteps[]|select(.remotePlacement.nodeId==$n)]|length')
  low_was_lost=$(cli service show low | jq -er --arg n "$lost_node" '[.replicaSteps[]|select(.remotePlacement.nodeId==$n)]|length')
  [[ $high_was_lost != 0 && $low_was_lost != 0 ]]
  connect high
  wait_for 20 visit / >/dev/null
  watch_requests >"$scratch/requests" &
  visitor=$!
  record_visitor=$visitor
  sleep 2
  power_at=$(now_ms)
  bash "$CVL_POWER" off 4
  sleep 5
  version=$(api --output json node show "$lost_node" | jq -er .version)
  remove_at=$(now_ms)
  api --output json node remove "$lost_node" --version "$version" --force >/dev/null
  for ((attempt=0;attempt<220;attempt++)); do
    now=$(now_ms)
    if ((seen_high == 0)) && replicas_ready high 3 && ! placed_on high "$lost_node"; then seen_high=$now; fi
    if ((seen_low == 0)) && replicas_ready low 3 && ! placed_on low "$lost_node"; then seen_low=$now; fi
    if recovered; then restored=$(now_ms); break; fi
    sleep 1
  done
  end_at=$(now_ms)
  kill "$visitor" 2>/dev/null || true
  wait "$visitor" 2>/dev/null || true
  record_visitor=
  traffic_window() {
    awk -v start="$power_at" -v up="$end_at" '$1 >= start && $1 <= up {
      samples++; if ($2 == 0) {failed++; if (!since) since=$1} else if (since) {gap=$1-since;if(gap>max)max=gap;since=0}
    } END {if (since && up-since>max)max=up-since; printf "requests=%d failed=%d longest_gap_ms=%d\n",samples,failed,max; exit !samples}' "$scratch/requests"
  }
  record_replaced() { ((restored > remove_at)) && printf 'after_force_remove_ms=%d replicas=6' "$((restored-remove_at))"; }
  record_priority() {
    if ((seen_high == 0 || seen_low == 0)); then
      printf 'high_ready=%d low_ready=%d' "$((seen_high > 0))" "$((seen_low > 0))"
      return 1
    fi
    printf 'high_ready_ms=%d low_ready_ms=%d' "$((seen_high-remove_at))" "$((seen_low-remove_at))"
    ((seen_high > 0 && seen_low > seen_high))
  }
  returns() {
    bash "$CVL_POWER" on 4 && wait_for 100 "$CVL_SSH" "$lost_address" true &&
      wait_for 60 "$CVL_SSH" "$lost_address" sudo -n systemctl is-active --quiet canaveral-containerd.service || return 1
    printf 'returned_guests=1'
  }
  no_duplicates() {
    for attempt in 1 2 3 4 5; do
      recovered && no_running_tasks || return 1
      sleep 2
    done
    printf 'samples=5 copies_on_removed_node=0 ready_replicas=6'
  }
  check 'abrupt loss with continuous requests' traffic_window || true
  check 'force removal and replacement elsewhere' record_replaced || true
  check 'highest priority starts first' record_priority || true
  check 'lost node returns' returns || true
  check 'no duplicate execution' no_duplicates || true
}
