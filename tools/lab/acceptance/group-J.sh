#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.

now_ms() { date +%s%3N; }

renewal_default_ready() {
  local leader address id environment report index=0
  leader=$(settled_control_term | jq -er '.[0]') || return 1
  while read -r address id; do
    environment=$("$CVL_SSH" "$address" sudo -n systemctl show canaveral-core.service --property=Environment --value </dev/null) || return 1
    [[ $environment != *CANAVERAL_CORE_ORDINARY_RENEWAL=* ]] || return 1
    report=$("$CVL_SSH" "$address" sudo -n cat /run/canaveral-core/status.json </dev/null) || return 1
    jq -e --arg leader "$leader" --arg id "$id" '
      .raftLeader.nodeId == $leader and .renewalRosterPin == null and
      ($id != $leader or .leaderRenewal == "enabled")' <<<"$report" >/dev/null || return 1
    index=$((index + 1))
    ((index < 3)) || break
  done <"$CVL_TEST_TMP/nodes.tsv"
  ((index == 3)) && printf 'voters=%s renewal=enabled explicit_setting=absent pinned_roster=absent' "$index"
}

renewal_control_set_ready() {
  local voters
  voters=$(awk 'NR <= 3 {print $2}' "$CVL_TEST_TMP/nodes.tsv" | jq -Rsc 'split("\n")[:-1]') || return 1
  api --output json node control-set | jq -e --argjson voters "$voters" '
    ($voters | length) == 3 and .pending == null and (.current.voterSets | length) == 1 and
    (.current.voterSets[0] | sort) == ($voters | sort)' >/dev/null
}

renewal_task() {
  "$CVL_SSH" "$1" sudo -n bash -euc '
    set -o pipefail
    ctr=$(find /var/lib/canaveral-containers -name ctr -type f -print -quit)
    [[ -x $ctr ]]
    ctl=("$ctr" --address /run/canaveral-containerd/containerd.sock)
    namespaces=$("${ctl[@]}" namespaces list -q)
    for ns in $namespaces; do
      "${ctl[@]}" -n "$ns" tasks list | awk -v ns="$ns" "\$3 == \"RUNNING\" {print ns, \$1, \$2}"
    done | sort
  ' </dev/null
}

renewal_service() {
  local name=$1 script=$2
  jq -cn --arg name "$name" --arg image "$CVL_IMAGE" --arg program "$script" '
    {stack:$name,services:{($name):{architecture:"x86_64",replicas:1,containers:{
      web:{image:$image,cpu:"0.1",memory:"32MiB",command:["/bin/sh","-ec"],args:[$program],ports:{http:8080},clients:["http"]}}}}}' \
    >"$scratch/$name.json" &&
    apply "$scratch/$name.json" >/dev/null
}

renewal_task_unchanged() {
  local tasks attempt
  for ((attempt = 1; attempt <= 3; attempt++)); do
    if tasks=$(renewal_task "$1"); then
      if grep -Fxq -- "$2" <<<"$tasks"; then return 0; fi
      printf 'original task no longer running on %s\n' "$1" >&2
      return 1
    fi
    if ((attempt < 3)); then sleep 1; fi
  done
  printf 'could not read running tasks on %s after %d attempts\n' "$1" "$((attempt - 1))" >&2
  return 1
}

# A session belongs to one address and port, and control refuses another port.
# Move the tunnel of the lab instead of opening a second one.
use_control() {
  local address=$1 attempt
  kill "${record_api_tunnel:-${CVL_API_TUNNEL:?}}" 2>/dev/null || true
  for ((attempt = 0; attempt < 10; attempt++)); do
    "$CVL_SSH" "$address" --forward "$CVL_PORT" "$CVL_PORT" >"$scratch/api-tunnel.log" 2>&1 </dev/null &
    record_api_tunnel=$!
    sleep 2
    if kill -0 "$record_api_tunnel" 2>/dev/null; then
      wait_for 20 api --output json node list >/dev/null
      return
    fi
  done
  return 1
}

renewal_voter_report() {
  control_report "$1" | jq -cer --arg outage "$2" --arg leader "$3" --argjson term "$4" '
    select(.status == "known" and .nodeId != null and .term != null and
      ($outage != "leader" or (.nodeId != $leader and .term > $term)))'
}

renewal_trace_voter() {
  local name=$1 address=$2 cut=$3 outage=$4 leader=$5 term=$6 report seen=0 attempt
  for ((attempt = 1; attempt <= 40; attempt++)); do
    if report=$(renewal_voter_report "$address" "$outage" "$leader" "$term"); then
      seen=$(now_ms)
      break
    fi
    sleep .25
  done
  if ((seen)); then
    printf '%s voter=%s reported_ms=%d %s\n' "$name" "$address" "$((seen - cut))" "$report"
  else
    printf '%s voter=%s no_qualifying_leader_report\n' "$name" "$address"
  fi
}

renewal_trace_journal() {
  local address=$1 cut=$2 returned=$3
  timeout 12 "$CVL_SSH" "$address" sudo -n journalctl -u canaveral-core.service --no-pager -o cat \
    --since "@$((cut / 1000))" --until "@$((returned / 1000 + 1))" </dev/null |
    jq -Rc --arg voter "$address" '
      fromjson? | objects | select(.timestamp | strings | test("^[0-9T:Z.+-]+$")) | .fields as $f |
      if $f.message == "api request" and ($f.status | type == "number") and $f.status >= 400 then
        {time: .timestamp, voter:$voter, event:"api_request_refused", status:$f.status}
      elif $f.condition == "client_connection_closed" and ($f.cause | strings | test("^[a-z_]+$")) then
        {time: .timestamp, voter:$voter, event:$f.condition, cause:$f.cause, duration_ms:$f.milliseconds}
      elif ((.target // "") | startswith("openraft")) and
        (($f.message // "") | test("leader|elect|vote"; "i")) then
        {time: .timestamp, voter:$voter, event:"raft_leadership", term:$f.term}
      else empty end' | awk 'NR <= 80'
}

renewal_during_control_outage() {
  local outage=$1 host=$2 task=$3 marker=$4 leader term address slot survivor before confirmed attempt
  local started power_off ended returned until visitor direct current voter probe first_write operation
  local fault=0 task_failed=0 name="renewal-$1" stop="$scratch/renewal-$1-stop"
  local trace=${CVL_RENEWAL_TRACE:-$scratch/renewal-trace.log}
  operation=$(node -p 'require("node:crypto").randomUUID()') || return 1
  for ((attempt = 1; attempt <= 3; attempt++)); do
    wait_for_control 20 || continue
    before=$(settled_control_term) || continue
    read -r leader term < <(jq -er 'join(" ")' <<<"$before") || continue
    read -r slot address < <(awk -v id="$leader" -v outage="$outage" '
      NR <= 3 && (($2 == id) == (outage == "leader")) {print NR, $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || continue
    survivor=$(awk -v slot="$slot" 'NR <= 3 && NR != slot {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return 1

    # Keep both tunnels on a surviving voter and confirm the target after they open.
    if ! use_control "$survivor" || ! connect renew-web || ! wait_for 20 renewal_page "$marker"; then
      printf 'could not reach the original HTTP service through voter %s before the cut\n' "$survivor" >&2
      return 1
    fi
    if confirmed=$(settled_control_term) && [[ $confirmed == "$before" ]]; then break; fi
    printf 'control leadership changed or became unreadable while selecting the %s to cut (attempt %s)\n' "$outage" "$attempt" >&2
  done
  if ((attempt > 3)); then
    printf 'could not confirm a stable %s to cut after three attempts\n' "$outage" >&2
    return 1
  fi

  started=$(now_ms)
  renewal_requests "$marker" "$stop" >"$scratch/$name-requests" &
  visitor=$!
  record_visitor=$visitor
  renewal_direct_requests "$host" "${task##* }" "$marker" "$stop" >"$scratch/$name-direct" &
  direct=$!
  record_direct_visitor=$direct
  if bash "$CVL_POWER" off "$slot"; then
    power_off=$(now_ms)
    printf '%s cut_unix_ms=%s target=%s tunnel_voter=%s leader_before=%s term_before=%s observation_start_unix_ms=%s\n' \
      "$name" "$power_off" "$address" "$survivor" "$leader" "$term" "$started" >>"$trace"
    while read -r voter; do
      renewal_trace_voter "$name" "$voter" "$power_off" "$outage" "$leader" "$term" >>"$trace" &
      record_voter_probes+=("$!")
    done < <(awk -v slot="$slot" 'NR <= 3 && NR != slot {print $1}' "$CVL_TEST_TMP/nodes.tsv")
    until=$((power_off + 150000))
    if wait_for 20 api --operation-id "$operation" --output json project --organisation "$org" create "$name-write" >/dev/null; then
      first_write=$(now_ms)
      printf '%s first_write_accepted_ms=%d\n' "$name" "$((first_write - power_off))" >>"$trace"
    else
      printf 'ordinary write was not accepted during the %s outage\n' "$outage" >&2
      fault=1
    fi
    # A new service must be placed while the failed machine is still off.
    if ! wait_for 20 renewal_service "$name" "$app_start" || ! wait_for 70 replicas_ready "$name" 1; then
      printf 'new service %s did not become ready with the %s powered off\n' "$name" "$outage" >&2
      fault=1
    fi
    if ! current=$(wait_for 12 renewal_voter_report "$survivor" "$outage" "$leader" "$term"); then
      printf 'no confirmed leader for the surviving voters during the %s outage (term before cut %s)\n' "$outage" "$term" >&2
      fault=1
    fi
    while :; do
      if ((! task_failed)) && ! renewal_task_unchanged "$host" "$task"; then
        task_failed=1
        fault=1
      fi
      if (($(now_ms) >= until)); then break; fi
      sleep 3
    done
    ended=$(now_ms)
    printf '%s power_on_requested_ms=%d\n' "$name" "$((ended - power_off))" >>"$trace"
    if ! bash "$CVL_POWER" on "$slot" || ! wait_for 150 "$CVL_SSH" "$address" true; then
      printf 'powered-off voter %s did not return over SSH\n' "$address" >&2
      fault=1
    fi
    if ! wait_for_control 60; then
      printf 'control reports did not settle after voter %s returned\n' "$address" >&2
      fault=1
    fi
    if ! wait_for 20 renewal_control_set_ready; then
      printf 'control did not report all three expected voters after %s returned\n' "$address" >&2
      fault=1
    fi
    if ! wait_for 20 renewal_default_ready >/dev/null; then
      printf 'default ordinary renewal was not ready after voter %s returned\n' "$address" >&2
      fault=1
    fi
    if ((! task_failed)) && ! renewal_task_unchanged "$host" "$task"; then fault=1; fi
    if ! wait_for 20 renewal_page "$marker"; then
      printf 'original HTTP boot marker did not return after voter %s came back\n' "$address" >&2
      fault=1
    fi
    returned=$(now_ms)
    printf '%s recovery_checks_finished_ms=%d\n' "$name" "$((returned - power_off))" >>"$trace"
  else
    printf 'could not power off the selected %s at %s\n' "$outage" "$address" >&2
    fault=1
  fi
  # Let probes that started inside the observation window report their result.
  touch "$stop"
  wait "$visitor" 2>/dev/null || true
  record_visitor=
  wait "$direct" 2>/dev/null || true
  record_direct_visitor=
  for probe in ${record_voter_probes[@]+"${record_voter_probes[@]}"}; do
    kill "$probe" 2>/dev/null || true
    wait "$probe" 2>/dev/null || true
  done
  record_voter_probes=()
  if [[ -n ${returned:-} ]]; then
    printf 'tunnel_total '
    if ! continuous_requests "$scratch/$name-requests" "$started" "$returned"; then
      printf 'HTTP continuity failed during the power cut or recovery of voter %s\n' "$address" >&2
      fault=1
    fi
    printf ' tunnel_outage '
    if ! continuous_requests "$scratch/$name-requests" "$started" "$ended"; then
      printf 'tunnel HTTP failed its outage limit for voter %s\n' "$address" >&2
      fault=1
    fi
    printf ' tunnel_return '
    if ! continuous_requests "$scratch/$name-requests" "$ended" "$returned"; then
      printf 'tunnel HTTP failed its recovery limit for voter %s\n' "$address" >&2
      fault=1
    fi
    printf ' direct_app '
    if ! continuous_requests "$scratch/$name-direct" "$started" "$returned" strict; then
      printf 'direct HTTP on the container host failed its continuity limit during the %s trial\n' "$outage" >&2
      fault=1
    fi
    printf ' powered_off_ms=%d observed_ms=%d' "$((ended - power_off))" "$((returned - started))"
    awk -v name="$name" -v cut="$power_off" -v end="$returned" -v voter="$survivor" '
      $1 <= end && (!$2 || $3 > 500) {
        printf "%s tunnel_voter=%s sample_start_ms=%d duration_ms=%d curl_exit=%d http=%s\n",
          name, voter, $1-cut, $3, $4, $5
      }' "$scratch/$name-requests" >>"$trace"
    printf '%s survivor_journal voter=%s\n' "$name" "$survivor" >>"$trace"
    renewal_trace_journal "$survivor" "$power_off" "$returned" >>"$trace" ||
      printf '%s survivor_journal incomplete\n' "$name" >>"$trace"
  fi
  ((fault == 0)) || return 1
  printf ' same_task=1 same_boot_marker=1 new_service_placed=1 control_term_before=%s control_term_during=%s' \
    "$term" "$(jq -er .term <<<"$current")"
}

renewal_page() { [[ $(visit /) == "$1" ]]; }
renewal_requests() {
  local at finished result curl_exit status body=$scratch/renewal-page
  while [[ ! -e $2 ]]; do
    result=0 curl_exit=0
    # Each local HTTP request opens a separate private tunnel connection.
    at=$(now_ms)
    status=$(curl --fail --silent --max-time 3 --output "$body" --write-out '%{http_code}' \
      http://127.0.0.1:19808/) || curl_exit=$?
    if ((curl_exit == 0)) && [[ $(<"$body") == "$1" ]]; then result=1; fi
    finished=$(now_ms)
    printf '%s %s %s %s %s\n' "$at" "$result" "$((finished - at))" "$curl_exit" "${status:-000}"
    sleep .25
  done
}

renewal_app_page() {
  [[ $2 =~ ^[1-9][0-9]*$ ]] &&
    [[ $(timeout 5 "$CVL_SSH" "$1" sudo -n nsenter --net="/proc/$2/ns/net" \
      curl --silent --fail --max-time 3 http://127.0.0.1:8080/ </dev/null) == "$3" ]]
}

renewal_direct_requests() {
  local at result
  while [[ ! -e $4 ]]; do
    at=$(now_ms) result=0
    if renewal_app_page "$1" "$2" "$3"; then result=1; fi
    printf '%s %s\n' "$at" "$result"
    sleep 1
  done
}

scenario() {
  : "${CVL_POWER:?}" "${CVL_API_TUNNEL:?}"
  local host_id host task marker
  if ! check 'ordinary renewal is enabled by default on installed control' wait_for 45 renewal_default_ready; then
    skip_check 'ordinary renewal survives an offline follower' 'default renewal did not become ready'
    skip_check 'ordinary renewal survives an offline leader' 'default renewal did not become ready'
    return
  fi
  local script='mkdir -p /tmp/www
    cat /proc/sys/kernel/random/uuid >/tmp/www/index.html
    exec httpd -f -p 8080 -h /tmp/www'
  step='place the renewal witness container'
  renewal_service renew-web "$script" && wait_for 150 replicas_ready renew-web 1 || return 1
  host_id=$(cli service show renew-web | jq -er '.replicaSteps[0].remotePlacement.nodeId') || return 1
  host=$(awk -v id="$host_id" 'NR > 3 && $2 == id {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv") || return 1
  [[ -n $host ]] || return 1
  task=$(renewal_task "$host") && [[ $(wc -l <<<"$task") == 1 && -n $task ]] || return 1
  # Open the first connection before either cut. The shared connect helper
  # performs the just-in-time sign-in when device enrolment requires it.
  connect renew-web && wait_for 20 visit / >/dev/null || return 1
  marker=$(visit /) && [[ $marker =~ ^[0-9a-f-]{36}$ ]] || return 1
  if ! wait_for 20 renewal_app_page "$host" "${task##* }" "$marker"; then
    printf 'could not read the initial HTTP boot marker directly on host %s\n' "$host" >&2
    return 1
  fi

  check 'ordinary renewal survives an offline follower' renewal_during_control_outage follower "$host" "$task" "$marker" || true
  check 'ordinary renewal survives an offline leader' renewal_during_control_outage leader "$host" "$task" "$marker" || true
}
