#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
probe_service() {
  local name=$1 internet=$2
  jq -cn --arg name "$name" --arg image "$CVL_IMAGE" --argjson internet "$internet" '
    {architecture:"x86_64",internet:$internet,containers:{($name):{
      image:$image,memory:"32MiB",command:["/bin/httpd","-f","-p","8080","-h","/www"],ports:{http:8080},clients:["http"]}}}'
}
reach() {
  local result
  result=$(visit "/cgi-bin/reach?$1") && [[ $result == "$2" ]]
}
isolate() {
  local slot
  for slot in 1 2 3 4 5 6; do reach "node$slot" closed || return 1; done
  printf 'nodes=6 connections=0'
}
internet() {
  reach internet "$1" || return 1
  if [[ $1 == closed ]]; then printf 'connections=0'; else printf 'connections=1'; fi
}
control_service() {
  wait_for 150 replicas_ready "$1" 1 && connect "$1" && wait_for 15 probe_reachable
}
probe_reachable() { [[ $(visit /) == acceptance ]]; }
after_restart() {
  local name node address seen=' ' count=0 before after
  for name in opted default; do
    node=$(cli service show "$name" | jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId') || return
    address=$(awk -v node="$node" '$2 == node {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return
    [[ -n $address ]] || return 1
    [[ $seen != *" $address "* ]] || continue
    seen+="$address "
    before=$(executor_invocation "$address") || return
    "$CVL_SSH" "$address" sudo -n systemctl restart canaveral-executor.service >/dev/null || return 1
    after=$(executor_invocation "$address") || return
    [[ -n $before && -n $after && $before != "$after" ]] || return 1
    count=$((count + 1))
  done
  for name in opted default; do
    if ! control_service "$name"; then return 75; fi
    if [[ $name == opted ]]; then wait_for 30 reach internet reachable || return 1
    else wait_for 30 reach internet closed || return 1; fi
    isolate >/dev/null || return 1
  done
  printf 'executor_restarts=%d policies_rechecked=4' "$count"
}
executor_invocation() { "$CVL_SSH" "$1" systemctl show -p InvocationID --value canaveral-executor.service; }
scenario() {
  step='check control connectivity and apply policy probes'
  local address opted_reached=0 default_reached=0
  for address in $CVL_NODES; do
    timeout 4 bash -c 'exec 9<>"/dev/tcp/$1/22"' bash "$address"
  done
  jq -cn --argjson opted "$(probe_service opted true)" --argjson default "$(probe_service default false)"     '{stack:"reach",services:{opted:$opted,default:($default | del(.internet))}}' >"$app"
  apply "$app" >/dev/null
  if control_service opted; then
    opted_reached=1
    check 'opted-in internet access' internet reachable || true
    check 'opted-in node isolation' isolate || true
  else
    skip_check 'opted-in internet access' 'could not reach the opted-in probe service'
    skip_check 'opted-in node isolation' 'could not reach the opted-in probe service'
  fi
  if control_service default; then
    default_reached=1
    check 'default internet denial' internet closed || true
    check 'default node isolation' isolate || true
  else
    skip_check 'default internet denial' 'could not reach the default probe service'
    skip_check 'default node isolation' 'could not reach the default probe service'
  fi
  if ((opted_reached && default_reached)); then
    check 'all policies after executor restart' after_restart || true
  else
    skip_check 'all policies after executor restart' 'both probes must be reachable before restarting their executors'
  fi
}
