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
replaced_elsewhere() {
  replicas_ready "$1" 3 && cli service show "$1" | jq -e --arg node "$lost_node" '
    (.replicaSteps | length) == 3 and all(.replicaSteps[];
      .remotePlacement.state == "placed" and .remotePlacement.nodeId != $node)' >/dev/null
}
recovered() {
  replaced_elsewhere "$high_app" && replaced_elsewhere "$low_app"
}
running_tasks() {
  "$CVL_SSH" "$1" sudo -n bash -euc '
    ctr=$(find /var/lib/canaveral-containers -name ctr -type f -print -quit)
    [[ -x $ctr ]]
    ctl=("$ctr" --address /run/canaveral-containerd/containerd.sock)
    all=$("${ctl[@]}" namespaces list -q)
    count=0
    for ns in $all; do
      tasks=$("${ctl[@]}" -n "$ns" tasks list -q)
      while IFS= read -r task; do
        if [[ -n $task ]]; then count=$((count + 1)); fi
      done <<<"$tasks"
    done
    printf "%d\n" "$count"
  ' </dev/null
}
# How many containers each container host runs, such as "n4:0,n5:3,n6:3".
task_counts() {
  local address slot=0 counts='' count
  while read -r address _; do
    slot=$((slot + 1))
    if ((slot <= 3)); then continue; fi
    count=$(running_tasks "$address") && [[ $count =~ ^[0-9]+$ ]] || return
    counts+="${counts:+,}n$slot:$count"
  done <"$CVL_TEST_TMP/nodes.tsv"
  printf '%s' "$counts"
}
# How many copies control placed on each of them, in the same form.
placed_counts() {
  local documents node slot=0 counts='' count
  documents=$(cli service show "$high_app" && cli service show "$low_app") || return
  while read -r _ node; do
    slot=$((slot + 1))
    if ((slot <= 3)); then continue; fi
    count=$(jq -sr --arg node "$node" '[.[].replicaSteps[].remotePlacement |
      select(.state == "placed" and .nodeId == $node)] | length' <<<"$documents") || return
    counts+="${counts:+,}n$slot:$count"
  done <"$CVL_TEST_TMP/nodes.tsv"
  printf '%s' "$counts"
}
# True for six containers in total and none on the machine that was removed.
six_elsewhere() {
  [[ ,$1, == *",n$lost_slot:0,"* ]] && awk -F'[:,]' '{for (i=2; i<=NF; i+=2) sum+=$i} END {exit sum != 6}' <<<"$1"
}
scenario() {
  : "${CVL_POWER:?}"
  local high low high_app=one low_app=two levels highest lowest now version seen_high=0 seen_low=0 high_nodes low_nodes
  local remove_at restored=0 power_at end_at attempt lost_slot initial_tasks
  step='apply both priorities and confirm initial placement'
  jq -cn --arg image "$CVL_IMAGE" --arg program "$app_start" '
    {stack:"loss",services:(["one","two"]|map({key:.,value:{architecture:"x86_64",replicas:3,containers:{
      web:{image:$image,memory:"32MiB",command:["/bin/sh","-ec"],args:[$program],ports:{http:8080},clients:["http"]}}}})|from_entries)}' >"$app"
  apply "$app" >/dev/null
  high=$(cli service show one | jq -er .id)
  low=$(cli service show two | jq -er .id)
  # Work of one level that waits equally long goes by ID. The highest level goes
  # to the ID that would lose, so that only the level can put it first.
  if [[ $high < $low ]]; then
    high_app=two low_app=one
    read -r high low <<<"$low $high"
  fi
  levels=$(api --output json priority show)
  highest=$(jq -er '.levels[0].id' <<<"$levels")
  lowest=$(jq -er '.levels[-1].id' <<<"$levels")
  [[ $highest != "$lowest" ]]
  api --output json priority maximum --organisation "$org" --project "$project" --level "$highest" >/dev/null
  for setting in "$high:$highest" "$low:$lowest"; do
    api --output json priority set --organisation "$org" --project "$project" --app "${setting%:*}" --level "${setting##*:}" >/dev/null
  done
  wait_for 150 replicas_ready "$high_app" 3
  wait_for 150 replicas_ready "$low_app" 3
  high_nodes=$(cli service show "$high_app" | jq -er '[.replicaSteps[].remotePlacement.nodeId] | unique[]')
  low_nodes=$(cli service show "$low_app" | jq -er '[.replicaSteps[].remotePlacement.nodeId] | unique[]')
  read -r lost_slot lost_address lost_node < <(awk -v high="$high_nodes" -v low="$low_nodes" '
    NR >= 4 && index("\n" high "\n", "\n" $2 "\n") && index("\n" low "\n", "\n" $2 "\n") {print NR, $1, $2; exit}' "$CVL_TEST_TMP/nodes.tsv")
  initial_tasks=$(running_tasks "$lost_address") || initial_tasks=0
  step='start continuous requests and force-remove the powered-off host'
  wait_for_control 60
  connect "$high_app"
  wait_for 20 visit / >/dev/null
  watch_requests >"$scratch/requests" &
  visitor=$!
  record_visitor=$visitor
  sleep 2
  power_at=$(now_ms)
  bash "$CVL_POWER" off "$lost_slot"
  sleep 5
  force_remove() {
    version=$(retry_read api --output json node show "$lost_node" | jq -er .version) || return
    remove_at=$(now_ms)
    api --output json node remove "$lost_node" --version "$version" --force >/dev/null || return
    for ((attempt=0;attempt<220;attempt++)); do
      now=$(now_ms)
      if ((seen_high == 0)) && replaced_elsewhere "$high_app"; then seen_high=$now; fi
      if ((seen_low == 0)) && replaced_elsewhere "$low_app"; then seen_low=$now; fi
      if ((seen_high > 0 && seen_low > 0)); then
        restored=$(now_ms)
        printf 'after_force_remove_ms=%d replicas=6' "$((restored-remove_at))"
        return
      fi
      sleep 1
    done
    return 1
  }
  check 'force removal and replacement elsewhere' force_remove || true
  end_at=$(now_ms)
  kill "$visitor" 2>/dev/null || true
  wait "$visitor" 2>/dev/null || true
  record_visitor=
  record_priority() {
    if ((seen_high == 0 || seen_low == 0)); then
      printf 'high_ready=%d low_ready=%d' "$((seen_high > 0))" "$((seen_low > 0))"
      return 1
    fi
    # The level decides who gets a machine first. Which copy is ready first also
    # depends on how fast each one starts.
    local high_reserved low_reserved
    high_reserved=$(first_reserved "$high" "$power_at") && low_reserved=$(first_reserved "$low" "$power_at") || return 1
    printf 'high_ahead_ms=%d high_ready_ms=%d low_ready_ms=%d' "$((low_reserved-high_reserved))" \
      "$((seen_high-remove_at))" "$((seen_low-remove_at))"
    ((high_reserved < low_reserved))
  }
  # The executor is the program that could start an old copy again.
  executor_pid() {
    "$CVL_SSH" "$lost_address" sudo -n systemctl is-active --quiet canaveral-executor.service </dev/null &&
      "$CVL_SSH" "$lost_address" sudo -n systemctl show --property MainPID --value canaveral-executor.service </dev/null
  }
  boots_again() {
    local service
    bash "$CVL_POWER" on "$lost_slot" && wait_for 150 "$CVL_SSH" "$lost_address" true || return 1
    for service in canaveral-containerd canaveral-core canaveral-executor; do
      wait_for 60 "$CVL_SSH" "$lost_address" sudo -n systemctl is-active --quiet "$service.service" || return 1
    done
    printf 'returned_guests=1 active_services=3'
  }
  returned_node_log() {
    timeout 30 "$CVL_SSH" "$lost_address" sudo -n bash -euc '
      journalctl --no-pager -b -u canaveral-core -u canaveral-executor -n 40 -o cat
      systemctl show --property Id,ActiveState,SubState,NRestarts,ExecMainStatus canaveral-core canaveral-executor
    ' </dev/null >"$scratch/returned.log" 2>&1 || true
    node "$here/diagnostics.mjs" "$scratch/returned.log" >&2
  }
  no_duplicates() {
    # Longer than the lease of a start, which is 90 seconds.
    local samples=0 unanswered=0 until=$((SECONDS + 100)) pid seen placed
    if ! pid=$(executor_pid) || ((pid == 0)); then
      printf 'executor=not_running samples=0'
      return 1
    fi
    while ((SECONDS < until)); do
      # The hosts say what runs, also while control cannot answer.
      if ! seen=$(task_counts); then
        printf 'containers=unreadable samples=%d' "$samples"
        return 1
      fi
      if ! six_elsewhere "$seen"; then
        printf 'running=%s samples=%d' "$seen" "$samples"
        return 1
      fi
      if placed=$(placed_counts); then
        if [[ $seen != "$placed" ]]; then
          printf 'running=%s placed=%s samples=%d' "$seen" "$placed" "$samples"
          return 1
        fi
        samples=$((samples + 1))
      else
        unanswered=$((unanswered + 1))
      fi
      sleep 2
    done
    if [[ $(executor_pid) != "$pid" ]]; then
      printf 'executor=restarted samples=%d' "$samples"
      return 1
    fi
    if ((samples < 10 || unanswered > samples)) || ! wait_for 15 recovered; then
      printf 'samples=%d control_unanswered=%d' "$samples" "$unanswered"
      return 1
    fi
    # Nothing was counted while the last check waited.
    if ! seen=$(task_counts) || ! six_elsewhere "$seen" || ! placed=$(wait_for 5 placed_counts) || [[ $seen != "$placed" ]]; then
      printf 'last_running=%s last_placed=%s samples=%d' "${seen:-unreadable}" "${placed:-unreadable}" "$samples"
      return 1
    fi
    printf 'executor_running=1 watched_seconds=100 samples=%d control_unanswered=%d tasks_before_loss=%d copies_on_removed_node=0 ready_replicas=6' "$samples" "$unanswered" "$initial_tasks"
  }
  check 'abrupt loss with continuous requests' continuous_requests "$scratch/requests" "$power_at" "$end_at" || true
  if ((restored > 0)); then
    check 'highest priority starts first' record_priority || true
  else
    skip_check 'highest priority starts first' 'both replacement sets did not become ready'
  fi
  if check 'removed node boots again' boots_again; then
    if ((restored > 0 && initial_tasks >= 2)); then
      check 'no duplicate execution' no_duplicates || returned_node_log
    else
      skip_check 'no duplicate execution' 'the pre-loss task inventory or the replacement copies could not be established'
    fi
  else
    skip_check 'no duplicate execution' 'removed guest did not return to run the task inventory'
  fi
}
