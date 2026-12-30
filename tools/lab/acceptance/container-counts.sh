#!/usr/bin/env bash
# shellcheck disable=SC2154,SC2329 # Sourced by installed acceptance groups.
running_tasks() {
  timeout 10 "$CVL_SSH" "$1" sudo -n bash -euc '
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
placed_counts_for() {
  local documents node slot=0 counts='' count
  documents=$(cli service show "$1" && cli service show "$2") || return
  while read -r _ node; do
    slot=$((slot + 1))
    if ((slot <= 3)); then continue; fi
    count=$(jq -sr --arg node "$node" '[.[].replicaSteps[].remotePlacement |
      select(.state == "placed" and .nodeId == $node)] | length' <<<"$documents") || return
    counts+="${counts:+,}n$slot:$count"
  done <"$CVL_TEST_TMP/nodes.tsv"
  printf '%s' "$counts"
}
