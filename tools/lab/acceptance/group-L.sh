#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
# Group J moves the API tunnel to a surviving voter.
# shellcheck source=/dev/null
source "$(dirname "${BASH_SOURCE[0]}")/group-J.sh"
release_digest() {
  curl --silent --fail --head --max-time 3 --cacert "$CVL_REGISTRY/ca.pem" \
    --resolve "registry.example.com:5001:$CVL_RELEASE_REGISTRY_ADDR" \
    https://registry.example.com:5001/v2/lab/releases/manifests/release |
    tr -d '\r' | awk 'tolower($1)=="docker-content-digest:" {print $2}'
}

release_stack() {
  local digest=$1 mode=$2 file=$3 web worker
  web='mkdir -p /tmp/www; cat /release-image-version >/tmp/www/index.html; exec httpd -f -p 8080 -h /tmp/www'
  if [[ $mode == broken ]]; then web='exec sleep 601'; fi
  # The quoted parameters belong to the container's shell.
  # shellcheck disable=SC2016
  worker='if test "$(cat /release-image-version)" = v2; then printf "%s" "$1" >/data/value; fi; exec httpd -f -p 8080 -h /www'
  # The worker deliberately differs in the failed manifest. It must never enter service.
  if [[ $mode == broken ]]; then worker='printf unexpected >/data/value; exec sleep 602'; fi
  jq -n --arg digest "$digest" --arg write "$new_value" --arg web "$web" --arg worker "$worker" '
    {stack:"releases", services:([
      {name:"web",copies:3,args:[$web],mounts:{}},
      {name:"worker",copies:1,args:[$worker,"releases",$write],mounts:{notes:"/data"}}
    ] | map({key:.name, value:{
      architecture:"x86_64", replicas:.copies, containers:{http:{
        image:("registry.example.com:5001/lab/releases:release@"+$digest),
        cpu:"0.1", memory:"32MiB", command:["/bin/sh","-ec"],
        args:.args, ports:{http:8080}, clients:["http"], volumes:.mounts,
        health:{port:"http", interval:"2s", timeout:"1s", failures:2, successes:1}
      }}
    }}) | from_entries), volumes:{notes:{size:"64MiB"}}}' >"$file"
}

release_live_digests() {
  local service
  for service in web worker; do
    cli service show "$service" | jq -e --arg digest "$1" '
      .spec.workload.config.containers as $containers |
      ($containers | length) == 1 and
      all($containers[]; .name == "http" and .image.digest == $digest)' >/dev/null || return
  done
}

release_program_running() {
  local address
  # The candidate is the only container with this process. Query the host PID table.
  while read -r address _; do
    if timeout 4 "$CVL_SSH" "$address" sudo -n ps -C sleep -o args= </dev/null 2>/dev/null |
      grep -Exq '(/bin/)?sleep 601'; then
      return 0
    fi
  done < <(tail -n 3 "$CVL_TEST_TMP/nodes.tsv")
  return 1
}

watch_release_visitors() {
  local answer
  while :; do
    if answer=$(visit / 2>/dev/null); then
      case "$answer" in v1|v2) ;; *) answer=unexpected ;; esac
    else
      answer=failed
    fi
    printf '%s\n' "$answer"
    sleep .25
  done
}

watch_release_readiness() {
  local phase=$1 ready
  while :; do
    if ready=$(timeout 8 "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" \
      --output json service --organisation "$org" --project "$project" show web 2>/dev/null | jq -er '
      [.observed[] | select(.state == "ready") | .replica] | unique | length'); then
      printf '%s\n' "$ready"
      if [[ $phase == broken && $ready == 3 && ! -e $scratch/broken-candidate ]] &&
        release_program_running; then
        printf '3\n' >"$scratch/broken-candidate"
      fi
    else
      printf 'unavailable\n'
    fi
    sleep .4
  done
}

release_samples_started() { [[ -s $scratch/release-visits && -s $scratch/release-ready ]]; }

release_cli() {
  timeout 480 "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" \
    --output json stack --organisation "$org" --project "$project" "$@"
}

# Report the state and recent progress of each release in a form that fits
# the log sanitizer. Service settings and credentials are outside this view.
with_release_history() {
  local status=0
  "$@" || status=$?
  if (( status != 0 )); then
    printf '\nStack release history at failure (JSON):\n' >&2
    timeout 15 "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" \
      --output json stack --organisation "$org" --project "$project" releases "${release_diagnostic_stack:-releases}" |
      jq -c 'if length == 0 then [] else
        .[] | {number, result, pending, steps: [.steps[-2:][] | {service, action, at}]}
        end' >&2 || printf 'Release history could not be read.\n' >&2
  fi
  return "$status"
}

release_measurements() {
  local phase=$1
  awk -v phase="$phase" '
    FILENAME == ARGV[1] {visits++; if ($1=="v1") v1++; else if ($1=="v2") v2++; else failures++; next}
    {if ($1 !~ /^[0-9]+$/) {unreadable++; next}
     if (samples++==0 || $1<minimum) minimum=$1}
    END {
      printf "requests=%d v1=%d v2=%d failed=%d ready_samples=%d min_ready=%d unreadable=%d", visits, v1, v2, failures, samples, minimum, unreadable;
      exit !(visits>=3 && !failures && samples>=3 && minimum>=3 && !unreadable &&
        (phase=="broken" ? v2==visits : (v1>0 && v2>0)))
    }' "$scratch/release-visits" "$scratch/release-ready"
}

observe_release() {
  local phase=$1 command_status=0 measurement_status=0 started
  shift
  connect web || return
  wait_for 30 visit / >/dev/null || return
  watch_release_visitors >"$scratch/release-visits" &
  record_visitor=$!
  watch_release_readiness "$phase" >"$scratch/release-ready" &
  record_updater=$!
  if wait_for 10 release_samples_started; then
    started=$SECONDS
    "$@" || command_status=$?
    printf 'elapsed_seconds=%d ' "$((SECONDS - started))"
    sleep 2
  else
    command_status=1
  fi
  kill "$record_updater" "$record_visitor" 2>/dev/null || true
  wait "$record_updater" "$record_visitor" 2>/dev/null || true
  record_updater=''
  record_visitor=''
  release_measurements "$phase" || measurement_status=$?
  (( command_status == 0 && measurement_status == 0 ))
}

release_started() {
  release_cli releases releases | jq -e --argjson number "$1" '
    any(.[]; .number == $number and .result.state == "installing" and
      any(.steps[]; .service == "web" and .action == "started"))' >/dev/null
}

release_installed() {
  release_cli releases releases | jq -e --argjson number "$1" '
    any(.[]; .number == $number and .result.state == "installed")' >/dev/null
}

release_install_v2() {
  local result installer status=0
  cp "$CVL_REGISTRY/release-v2-digest" "$CVL_REGISTRY/next-tag" || return
  mv "$CVL_REGISTRY/next-tag" "$CVL_REGISTRY/release-tag" || return
  [[ $(release_digest) == "$digest_v2" ]] || return 1
  "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION"     --output table stack --organisation "$org" --project "$project" apply "$scratch/v2.json" --yes     >"$scratch/interrupted-release.log" 2>&1 &
  installer=$!
  if ! wait_for 45 release_started 2; then
    kill "$installer" 2>/dev/null || true
    wait "$installer" 2>/dev/null || true
    return 1
  fi
  kill -KILL "$installer" || return
  wait "$installer" 2>/dev/null || status=$?
  [[ $status == 137 ]] || return 1
  # Read history until control finishes, before starting another watch.
  wait_for 360 release_installed 2 || return
  result=$(release_cli watch releases 2) || return
  jq -e '.number == 2 and .result.state == "installed" and
    ([.steps[] | select(.action == "installed") | .service] | sort) == ["web","worker"]' <<<"$result" >/dev/null || return
  printf 'client_exit=%d completed_without_client=1 resumed_watch=1 ' "$status"
  wait_for 25 replicas_ready web 3 && wait_for 25 release_answer v2 && release_live_digests "$digest_v2"
}

release_install_broken() {
  local result code=0 reason generation
  generation=$(cli service show worker | jq -er .generation) || return
  release_cli apply "$scratch/broken.json" --yes \
    >"$scratch/broken.json.out" 2>"$scratch/broken.log" || code=$?
  (( code > 0 && code < 124 )) || return 1
  result=$(cli stack releases releases) || return
  reason=$(jq -er '.[0] | select(.number == 3 and .result.state == "stopped" and .result.service == "web" and
    (.result.recoveryError | not) and all(.steps[]; .service != "worker")) | .result.reason | select(. == "release_service_unready")' <<<"$result") || return
  grep -Fq "$reason" "$scratch/broken.log" || return
  wait_for 25 replicas_ready web 3 && wait_for 25 release_answer v2 || return
  [[ -s $scratch/broken-candidate ]] || return 1
  [[ $(cli service show worker | jq -er .generation) == "$generation" ]] || return 1
  printf 'stop_reason=%s unhealthy_process_seen=1 ready_while_unhealthy=%s ' "$reason" "$(cat "$scratch/broken-candidate")"
}

release_answer() { [[ $(visit /) == "$1" ]]; }

release_decline_rollback() {
  local command status=0
  printf -v command '%q ' "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" \
    --output table stack --organisation "$org" --project "$project" rollback releases
  printf 'n\n' | timeout 20 script -q -e -c "$command" /dev/null >"$scratch/rollback-prompt" || status=$?
  ((status == 5)) && awk '
    /Saved volume and database data stays as it is[.].*Go on[?] \[y\/N\]/ {prompt=1}
    END {exit !prompt}
  ' "$scratch/rollback-prompt" &&
    cli stack releases releases | jq -e 'map(.number) == [3,2,1]' >/dev/null
}

release_restore_v1() {
  local result
  result=$(release_cli rollback releases --yes 2>"$scratch/rollback.log") || return
  jq -e '.number == 4 and .restoredFrom == 1 and .result.state == "installed" and
    (.warning | contains("Saved volume and database data stays as it is.")) and
    ([.steps[] | select(.action == "installed") | .service] | sort) == ["web","worker"]' <<<"$result" >/dev/null || return
  grep -Fq 'Saved volume and database data stays as it is.' "$scratch/rollback.log" || return
  wait_for 25 replicas_ready web 3 && wait_for 25 release_answer v1 && release_live_digests "$digest_v1" || return
  [[ $(release_digest) == "$digest_v2" ]] || return 1
  printf 'restored_services=2 registry_tag_still_v2=1 warning_with_yes=1 warning_in_json=1 '
}

release_history() {
  local history
  history=$(cli stack releases releases) || return
  jq -e --arg v1 "$digest_v1" --arg v2 "$digest_v2" '
    (map(.services | sort_by(.name) | map({name,images})) ==
      ([$v1,$v2,$v2,$v1] | map(. as $digest |
        [{name:"web",images:{http:$digest}}, {name:"worker",images:{http:$digest}}]))) and
    map(.number) == [4,3,2,1] and
    map(.result.state) == ["installed","stopped","installed","installed"] and
    (map(select(.current == true) | .number) == [4]) and
    .[0].restoredFrom == 1 and
    all(.[]; (.createdBy.accountId | type == "string" and length > 0) and (.createdAt | type == "number" and . > 0)) and
    (map(.createdAt) == (map(.createdAt) | sort | reverse))' <<<"$history" >/dev/null || return
  printf 'releases=4 with_author_and_time=4 running_release=4 restored_from=1 digest_pins=8 v1_digest=%s v2_digest=%s' \
    "$digest_v1" "$digest_v2"
}

release_data_now() {
  wait_for 30 replicas_ready worker 1 && connect worker &&
    wait_for 30 worker_on_image "$1" && wait_for 30 match_value &&
    [[ $(cli volume list | jq -er '.items[] | select(.spec.name=="notes").id') == "$volume_id" ]]
}

worker_on_image() { [[ $(visit /cgi-bin/version) == "$1" ]]; }

witness_probe() { [[ $(curl --silent --fail --max-time 3 http://127.0.0.1:19809/) == acceptance ]]; }

witness_start() { # Sets witness_project of the scenario.
  witness_project=$(api --output json project --organisation "$org" create \
    "witness-$(basename "$scratch" | tr '[:upper:].' '[:lower:]-')" | jq -er .id) || return
  jq -n --arg image "$CVL_IMAGE" '
    {stack:"witness", services:{witness:{architecture:"x86_64", replicas:1, containers:{http:{
      image:$image, cpu:"0.1", memory:"32MiB", command:["/bin/sh","-ec"],
      args:["exec httpd -f -p 8080 -h /www"], ports:{http:8080}, clients:["http"]
    }}}}}' >"$scratch/witness.json" || return
  api --output json stack --organisation "$org" --project "$witness_project" \
    apply "$scratch/witness.json" --yes | jq -e .complete >/dev/null || return
  "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" --output json \
    connect --organisation "$org" --project "$witness_project" witness http \
    --listen 19809 >"$scratch/witness-tunnel" 2>"$scratch/witness.log" &
  scenario_children+=("$!")
  wait_for 30 witness_probe
}

witness_visits() {
  while [[ ! -e $scratch/stop-witness ]]; do
    if witness_probe 2>/dev/null; then printf 'ok\n'; else printf 'fail\n'; fi
    sleep .25
  done
}

witness_daemon_starts() {
  local address process
  while read -r address _; do
    process=$(timeout 8 "$CVL_SSH" "$address" sudo -n systemctl show canaveral-core.service \
      -p ActiveState -p ExecMainStartTimestampMonotonic </dev/null 2>/dev/null) || return
    awk -F= '
      $1=="ActiveState" && $2=="active" { active=1 }
      $1=="ExecMainStartTimestampMonotonic" && $2 ~ /^[1-9][0-9]*$/ { started=$2 }
      END { if (!active || !started) exit 1; print started }
    ' <<<"$process" || return
  done <"$CVL_TEST_TMP/nodes.tsv"
}

witness_daemons() {
  local starts
  while [[ ! -e $scratch/stop-witness ]]; do
    if starts=$(witness_daemon_starts) && [[ $starts == "$daemon_baseline" ]]; then
      printf 'ok\n'
    else
      printf 'fail\n'
    fi
    sleep 2
  done
}

witness_clock_ms() {
  if [[ -n ${EPOCHREALTIME:-} ]]; then
    local stamp=$EPOCHREALTIME
    printf '%s%.3s\n' "${stamp%.*}" "${stamp#*.}"
  else
    node -p 'Date.now()'
  fi
}

witness_api_error() {
  jq -Rrs '
    ([split("\n")[] | fromjson? | objects] | last // {}) |
    [((.apiCode // .code) | if type == "string" and test("^[a-z][a-z0-9_]{0,63}$") then . else "-" end),
      (.status | if type == "number" and floor == . and . >= 100 and . <= 599 then tostring else "-" end)] |
    join(" ")
  ' "$1"
}

witness_api_probe() {
  local deadline=$1 at finished count exit_code=0 result=fail code=- status=-
  at=$(witness_clock_ms)
  timeout "$deadline" "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" \
    --output json node list >"$scratch/node-list.json" 2>"$scratch/node-list.log" || exit_code=$?
  finished=$(witness_clock_ms)
  count=$(jq -ers 'select(length == 1) | .[0].items | arrays | length' "$scratch/node-list.json" 2>/dev/null) || count=-
  if ((exit_code == 0)); then
    status=200
    case "$count" in
      6) result=ok ;;
      -) code=invalid_response ;;
      *) code=unexpected_node_count ;;
    esac
  elif ((exit_code == 124)); then
    code=probe_timeout
  else
    read -r code status <<<"$(witness_api_error "$scratch/node-list.log")"
  fi
  printf '%s %s %d %d %s %s %s\n' "$result" "$at" "$((finished >= at ? finished - at : 0))" "$exit_code" "$count" "$code" "$status"
}

witness_control_api() {
  while [[ ! -e $scratch/stop-witness ]]; do
    witness_api_probe 8
    sleep .5
  done
}

witness_leader_state() {
  local voter=$1 raw guest_now report leader term state slot
  raw=$(timeout 4 "$CVL_SSH" "$voter" sudo -n bash -euc '
    date +%s
    cat /run/canaveral-core/status.json
  ' </dev/null 2>/dev/null) || raw=
  read -r guest_now <<<"$raw"
  if [[ ! $guest_now =~ ^[0-9]+$ ]] ||
    ! report=$(jq -er --argjson now "$guest_now" '
      .raftLeader as $leader |
      if (.reportedAt | type) != "number" or (.reportedAt < $now - 10 or .reportedAt > $now) then "stale - -"
      elif $leader.status == "known" and
        ($leader.nodeId | type == "string" and test("^[0-9a-f-]{36}$")) and
        ($leader.term | type == "number" and floor == . and . > 0) then
        "known \($leader.nodeId) \($leader.term)"
      else "unknown - -" end
    ' <<<"${raw#"$guest_now"}" 2>/dev/null); then
    printf 'unavailable - -\n'
    return
  fi
  read -r state leader term <<<"$report"
  slot=$(awk -v id="$leader" '$2 == id {print "guest-" NR; exit}' "$CVL_TEST_TMP/nodes.tsv")
  printf '%s %s %s\n' "$state" "${slot:--}" "$term"
}

witness_leader_event() {
  local phase=$1 state leader term
  read -r state leader term <<<"$2"
  printf 'leader_%s(at_ms=%s,state=%s,node=%s,term=%s)\n' "$phase" "$(witness_clock_ms)" "$state" "$leader" "$term"
}

witness_leaders() {
  local voter=$1 current=$2 sample
  while [[ ! -e $scratch/stop-witness ]]; do
    sleep 1
    [[ ! -e $scratch/stop-witness ]] || break
    sample=$(witness_leader_state "$voter")
    if [[ $sample != "$current" ]]; then
      witness_leader_event change "$sample"
      current=$sample
    fi
  done
  sample=$(witness_leader_state "$voter")
  if [[ $sample != "$current" ]]; then witness_leader_event change "$sample"; fi
  witness_leader_event end "$sample"
}

witness_samples_started() {
  [[ -s $scratch/witness-visits && -s $scratch/witness-api && -s $scratch/witness-daemons ]]
}

witness_measurement() {
  local ending unchanged=0 result=0
  ending=$(witness_daemon_starts) && [[ $ending == "$daemon_baseline" ]] && unchanged=6
  awk -v unchanged="$unchanged" '
    FILENAME == ARGV[1] {visits++; if ($1 != "ok") failed++}
    FILENAME == ARGV[2] {
      api++
      if ($7 != "-" && (!answered++ || $3 > slowest)) {slowest=$3; slowest_at=$2}
      if ($1 != "ok") {
        api_failed++
        failures=failures sprintf(" api_failure(at_ms=%s,elapsed_ms=%s,exit=%s,items=%s,code=%s,http_status=%s)", $2, $3, $4, $5, $6, $7)
      }
    }
    FILENAME == ARGV[3] {samples++; if ($1 != "ok") daemon_failed++}
    END {
      printf "other_app_requests=%d failed=%d api_requests=%d api_failed=%d daemon_samples=%d daemon_sample_failures=%d daemons_unchanged=%d",
        visits, failed, api, api_failed, samples, daemon_failed, unchanged
      if (answered) printf " slowest_api_ms=%d slowest_api_at_ms=%s", slowest, slowest_at
      else printf " slowest_api_ms=- slowest_api_at_ms=-"
      printf "%s ", failures
      exit !(visits>=3 && !failed && api>=3 && !api_failed && samples>=3 && !daemon_failed && unchanged==6)
    }' "$scratch/witness-visits" "$scratch/witness-api" "$scratch/witness-daemons" || result=$?
  tr '\n' ' ' <"$scratch/witness-leaders"
  return "$result"
}

release_does_not_restore_rejected_version() {
  local status=0 before after
  connect web && wait_for 25 release_answer v1 || return
  before=$(release_cli releases releases | jq -cS .) || return
  release_cli rollback releases --yes >"$scratch/second-rollback.json" 2>"$scratch/second-rollback.log" || status=$?
  (( status == 4 )) || return 1
  jq -Rrse 'split("\n") | map(fromjson? | objects | (.cause.code // .apiCode // .code) | strings) |
    last == "not_found"' "$scratch/second-rollback.log" >/dev/null || return
  after=$(release_cli releases releases | jq -cS .) || return
  [[ $before == "$after" ]] || return 1
  jq -e 'map(.number) == [4,3,2,1]' <<<"$after" >/dev/null || return
  wait_for 25 release_answer v1 && release_live_digests "$digest_v1" || return
  printf 'second_rollback_exit=%s refusal=not_found history_unchanged=1 v1_still_serving=1' "$status"
}

witness_new_leader() { # SURVIVING_VOTER OLD_SLOT OLD_TERM
  local known slot term
  read -r known slot term <<<"$(witness_leader_state "$1")"
  [[ $known == known && $slot == guest-* && $slot != "$2" && $term =~ ^[0-9]+$ ]] && (( term > $3 )) || return 1
  printf '%s %s %s\n' "$known" "$slot" "$term"
}

release_steps_remaining() {
  release_cli releases releases | jq -er --argjson number "$1" '
    .[] | select(.number == $number and .result.state == "installing") |
    (.services | length) - .result.position | select(. > 0)'
}

release_ended() {
  timeout 15 "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" \
    --output json stack --organisation "$org" --project "$project" releases releases |
    jq -er --argjson number "$1" '.[] | select(.number == $number) | .result.state | select(. != "installing")'
}

core_is_off() {
  local state
  state=$(timeout 10 "$CVL_SSH" "$1" sudo -n systemctl show canaveral-core.service --property=ActiveState --value </dev/null) &&
    [[ $state == inactive || $state == failed ]]
}

start_core() { timeout 30 "$CVL_SSH" "$1" sudo -n systemctl start canaveral-core.service </dev/null; }

# Everything here has to happen while the old leader is off, because it could
# win again as soon as it is back.
release_ends_without() { # OLD_ADDRESS OLD_SLOT OLD_TERM SURVIVING_VOTER
  local elected remaining ended result
  timeout 30 "$CVL_SSH" "$1" sudo -n systemctl stop canaveral-core.service </dev/null || return
  elected=$(wait_for 20 witness_new_leader "$4" "$2" "$3") || return
  remaining=$(wait_for 10 release_steps_remaining 5) || return
  result=$(wait_for 180 release_ended 5) || return
  ended=$(wait_for 5 witness_new_leader "$4" "$2" "$3") || return
  core_is_off "$1" || return
  printf 'steps_remaining_at_election=%s release_result=%s old_leader_off_at_end=1 ' "$remaining" "$result"
  witness_leader_event after_stop "$elected"
  witness_leader_event at_release_end "$ended"
  [[ $result == installed ]]
}

release_replace_leader() {
  local voter=$1 initial state slot term address before after installer status=0 probe
  initial=$(witness_leader_state "$voter")
  read -r state slot term <<<"$initial"
  [[ $state == known && $slot =~ ^guest-[1-3]$ && $term =~ ^[0-9]+$ ]] || return 1
  address=$(awk -v line="${slot#guest-}" 'NR == line {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")
  # The stopped node can neither report who replaced it nor carry the API.
  voter=$(awk -v line="${slot#guest-}" 'NR <= 3 && NR != line {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")
  [[ -n $address && -n $voter ]] || return 1
  use_control "$voter" || return
  before=$(witness_daemon_starts) || return
  release_cli apply "$scratch/v2.json" --yes >"$scratch/restart-release.json" 2>"$scratch/restart-release.log" &
  installer=$!
  scenario_children+=("$installer")
  wait_for 45 release_started 5 || return
  (
    while [[ ! -e $scratch/restart-probes-ended ]]; do
      witness_api_probe 8
      sleep .25
    done
  ) >"$scratch/restart-api-probe" &
  probe=$!
  scenario_children+=("$probe")
  printf 'stopped_leader=%s previous_term=%s ' "$slot" "$term"
  release_ends_without "$address" "$slot" "$term" "$voter" || status=1
  # The old leader comes back whatever happened.
  wait_for 3 start_core "$address" || status=1
  touch "$scratch/restart-probes-ended"
  wait "$probe"
  awk '$1 != "ok" {printf "restart_api_failure(at_ms=%s,exit=%s,code=%s,status=%s) ",$2,$4,$6,$7}' "$scratch/restart-api-probe"
  (( status == 0 )) || return 1
  wait "$installer" || return 1
  jq -e '.complete and .release.number == 5 and .release.result.state == "installed"' "$scratch/restart-release.json" >/dev/null || return
  after=$(witness_daemon_starts) || return
  paste <(printf '%s
' "$before") <(printf '%s
' "$after") | awk -v restarted="${slot#guest-}" '
    ($1 != $2) != (NR == restarted) {bad=1}
    END {exit (NR != 6 || bad)}
  ' || return
  printf 'release_completed=1'
}

partial_release_file() {
  local digest=$1 mode=$2 path=$3
  release_stack "$digest" healthy "$scratch/partial-source.json" || return
  jq --arg mode "$mode" '
    .stack = "partial" | del(.volumes) |
    .services |= with_entries(.key = ("partial-" + .key) |
      .value.replicas = 1 | .value.containers.http.volumes = {} |
      .value.containers.http.args = ["mkdir -p /tmp/www; echo ok >/tmp/www/index.html; exec httpd -f -p 8080 -h /tmp/www"]) |
    if $mode == "broken_second" then .services["partial-worker"].containers.http.args = ["exec sleep 603"]
    elif $mode == "pending_first" then
      .services["partial-web"].containers.http.args = ["exec sleep 604"] |
      .services["partial-web"].containers.http.health["start-period"] = "45s"
    else . end' "$scratch/partial-source.json" >"$path"
}

partial_release_digests() {
  local service
  for service in partial-web partial-worker; do
    cli service show "$service" | jq -e --arg digest "$1" '
      .spec.workload.config.containers as $containers |
      ($containers | length) == 1 and $containers[0].image.digest == $digest' >/dev/null || return
  done
}

release_rolls_back_after_second_service_fails() {
  local result status=0
  partial_release_file "$digest_v1" healthy "$scratch/partial-v1.json" || return
  partial_release_file "$digest_v2" healthy "$scratch/partial-v2.json" || return
  partial_release_file "$digest_v1" broken_second "$scratch/partial-broken.json" || return
  release_cli apply "$scratch/partial-v1.json" --yes |
    jq -e '.complete and .release.number == 1' >/dev/null || return
  release_cli apply "$scratch/partial-v2.json" --yes |
    jq -e '.complete and .release.number == 2' >/dev/null || return
  release_cli apply "$scratch/partial-broken.json" --yes \
    >"$scratch/partial-broken.out" 2>"$scratch/partial-broken.log" || status=$?
  (( status == 5 )) || return 1
  release_cli releases partial | jq -e '
    .[0] | .number == 3 and .result.state == "stopped" and
      .result.service == "partial-worker" and .result.reason == "release_service_unready" and
      any(.steps[]; .service == "partial-web" and .action == "installed")' >/dev/null || return
  cli service show partial-web |
    jq -e --arg digest "$digest_v1" '.spec.workload.config.containers[0].image.digest == $digest' >/dev/null || return
  result=$(release_cli rollback partial --yes) || return
  jq -e '.number == 4 and .restoredFrom == 2 and .result.state == "installed"' <<<"$result" >/dev/null || return
  partial_release_digests "$digest_v2" || return
  printf 'failed_service=partial-worker failed_release=3 restored_from=2'
}

partial_release_started() {
  release_cli releases partial | jq -e '
    .[0] | .number == 5 and .result.state == "installing" and
      any(.steps[]; .service == "partial-web" and .action == "started")' >/dev/null
}

release_replaces_an_install_with_rollback() {
  local installer status=0 result
  partial_release_file "$digest_v1" pending_first "$scratch/partial-pending.json" || return
  release_cli apply "$scratch/partial-pending.json" --yes \
    >"$scratch/partial-pending.out" 2>"$scratch/partial-pending.log" &
  installer=$!
  scenario_children+=("$installer")
  wait_for 25 partial_release_started || return
  result=$(release_cli rollback partial --yes) || return
  wait "$installer" || status=$?
  (( status == 5 )) || return 1
  jq -e '.number == 6 and .restoredFrom == 2 and .result.state == "installed"' <<<"$result" >/dev/null || return
  release_cli releases partial | jq -e '
    .[1] | .number == 5 and .result.state == "replaced" and .result.number == 6 and
      (.result.by.accountId | type == "string" and length > 0)' >/dev/null || return
  partial_release_digests "$digest_v2" || return
  printf 'replaced_release=5 replacement_release=6 restored_from=2'
}

# Every task of one container host, as "STATUS EXECUTION SERVES". The execution
# is the label that names the copy. SERVES is the directory of the web server
# when the task is exactly that program, and "-" for anything else, such as the
# shell that starts it.
release_tasks() {
  timeout 20 "$CVL_SSH" "$1" sudo -n bash -euc '
    set -o pipefail
    ctr=$(find /var/lib/canaveral-containers -name ctr -type f -print -quit)
    [[ -x $ctr ]]
    ctl=("$ctr" --address /run/canaveral-containerd/containerd.sock)
    all=$("${ctl[@]}" namespaces list -q)
    for ns in $all; do
      tasks=$("${ctl[@]}" -n "$ns" tasks list)
      while read -r task pid state; do
        if [[ -z $task || $task == TASK ]]; then continue; fi
        execution=$("${ctl[@]}" -n "$ns" containers info "$task" |
          jq -er ".Labels[\"canaveral.execution\"] | strings")
        serves=-
        for root in /tmp/www /www; do
          if printf "%s\0" httpd -f -p 8080 -h "$root" | cmp -s - "/proc/$pid/cmdline"; then serves=$root; fi
        done
        printf "%s %s %s\n" "$state" "$execution" "$serves"
      done <<<"$tasks"
    done
  ' </dev/null
}

# The same tasks as "STATUS REPLICA PERMIT SERVES". Control numbers permits per
# installation, so a permit names one copy of one service.
release_running() {
  local address slot=0 tasks state execution serves replica permit
  while read -r address _; do
    slot=$((slot + 1))
    if ((slot <= 3)); then continue; fi
    tasks=$(release_tasks "$address") || return 1
    while read -r state execution serves; do
      [[ -n $state ]] || continue
      [[ $execution =~ ^[0-9a-f-]{36}:[0-9a-f-]{36}:[0-9]+:([0-9]+):[0-9]+:00000000-0000-0000-([0-9a-f]{4})-([0-9a-f]{12})$ ]] || return 1
      replica=${BASH_REMATCH[1]} permit=$((16#${BASH_REMATCH[2]}${BASH_REMATCH[3]}))
      printf '%s %s %s %s\n' "$state" "$replica" "$permit" "$serves"
    done <<<"$tasks"
  done <"$CVL_TEST_TMP/nodes.tsv"
  ((slot == 6))
}

# What has to run: the ready copies that control reports, COUNT of them.
release_ready_tasks() { # COUNT SERVES, with the service on stdin
  jq -er --argjson count "$1" --arg serves "$2" '.generation as $generation |
    [.observed[] | select(.state == "ready" and .generation == $generation)] |
    select(length == $count and (map(.replica) | unique | length) == $count) |
    .[] | "RUNNING \(.replica) \(.permitId) \($serves)"'
}

# The hosts run exactly the two web copies and the witness app. A task that is
# none of them, or that cannot be read, fails.
release_runs_hand_changes() {
  local web witness running
  web=$(cli service show web | release_ready_tasks 2 /tmp/www) || return 1
  witness=$(api --output json service --organisation "$org" --project "$witness_project" show witness |
    release_ready_tasks 1 /www) || return 1
  running=$(release_running) || return 1
  if [[ $(sort <<<"$running") != "$(printf '%s\n' "$web" "$witness" | sort)" ]]; then
    printf 'tasks: %s; ready web: %s; ready witness: %s\n' "${running//$'\n'/, }" "${web//$'\n'/, }" "$witness" >&2
    return 1
  fi
}

release_keeps_hand_changes() {
  local result
  printf '{"workload":{"config":{"replicas":2}}}
' >"$scratch/release-copy-edit.json"
  cli service edit web --spec "$scratch/release-copy-edit.json" >/dev/null || return
  cli service stop worker --wait >/dev/null || return
  result=$(release_cli rollback releases --to 1 --yes) || return
  jq -e '.result.state == "installed" and .restoredFrom == 1' <<<"$result" >/dev/null || return
  cli service show web | jq -e '.spec.workload.config.replicas == 2' >/dev/null || return
  cli service show worker | jq -e '.spec.workload.config.stopped == true' >/dev/null || return
  release_live_digests "$digest_v1" || return
  # Look again after a pause, so a copy that starts late is seen too.
  wait_for 30 release_runs_hand_changes && sleep 5 && release_runs_hand_changes || return
  printf 'web_copies=2 worker_stopped=1 both_v1=1 running_web=2 running_worker=0'
}

scenario() {
  [[ $(awk 'END { print NR }' "$CVL_TEST_TMP/nodes.tsv") == 6 ]] || return 1
  local volume_value=72656c6561736573 new_value=76322d77726f7465 volume_id witness_project
  local before=0 after_update=0 after_failure=0 after_restore=0 warned=0
  local digest_v1 digest_v2 daemon_baseline voter leader child
  step='start probes in a separate project and on all six daemons'
  witness_start
  daemon_baseline=$(witness_daemon_starts)
  [[ $(wc -l <<<"$daemon_baseline") -eq 6 ]]
  voter=$(awk 'NR == 1 {print $1; exit}' "$CVL_TEST_TMP/nodes.tsv")
  leader=$(witness_leader_state "$voter")
  witness_leader_event start "$leader" >"$scratch/witness-leaders"
  witness_leaders "$voter" "$leader" >>"$scratch/witness-leaders" &
  scenario_children+=("$!")
  witness_visits >"$scratch/witness-visits" &
  scenario_children+=("$!")
  witness_control_api >"$scratch/witness-api" &
  scenario_children+=("$!")
  witness_daemons >"$scratch/witness-daemons" &
  scenario_children+=("$!")
  wait_for 10 witness_samples_started

  step='deploy the first release and write disposable volume data'
  digest_v1=$(release_digest)
  digest_v2=$(cat "$CVL_REGISTRY/release-v2-digest")
  [[ $digest_v1 =~ ^sha256:[a-f0-9]{64}$ && $digest_v2 =~ ^sha256:[a-f0-9]{64}$ && $digest_v1 != "$digest_v2" ]]
  release_stack "$digest_v1" healthy "$app"
  release_stack "$digest_v2" healthy "$scratch/v2.json"
  release_stack "$digest_v2" broken "$scratch/broken.json"
  apply "$app" | jq -e '.complete and .release.number == 1 and .release.result.state == "installed"' >/dev/null
  wait_for 60 replicas_ready web 3
  wait_for 60 replicas_ready worker 1
  release_live_digests "$digest_v1"
  volume_id=$(cli volume list | jq -er '.items[] | select(.spec.name=="notes").id')
  connect worker
  wait_for 30 visit "/cgi-bin/value?write=$volume_value" >/dev/null
  if release_data_now v1; then before=1; fi

  if check 'three web copies roll from version one to two under traffic' with_release_history observe_release update release_install_v2; then
    volume_value=$new_value
    if release_data_now v2; then after_update=1; fi
    if check 'the unhealthy release stops and working copies keep serving' with_release_history observe_release broken release_install_broken; then
      if release_data_now v2; then after_failure=1; fi
      if release_decline_rollback; then warned=1; fi
      if check 'one rollback command restores version one under traffic' with_release_history observe_release restore release_restore_v1; then
        if release_data_now v1; then after_restore=1; fi
      fi
    else
      skip_check 'one rollback command restores version one under traffic' 'the unhealthy release did not recover'
    fi
  else
    skip_check 'the unhealthy release stops and working copies keep serving' 'version two was not established'
    skip_check 'one rollback command restores version one under traffic' 'version two was not established'
  fi
  check 'release history identifies the author, time and running release' with_release_history release_history || true
  volume_measurement() {
    printf 'before=%d after_update=%d after_failure=%d after_rollback=%d matched_bytes=%d warning_before_confirmation=%d' \
      "$before" "$after_update" "$after_failure" "$after_restore" "$((after_restore * ${#volume_value} / 2))" "$warned"
    (( before && after_update && after_failure && after_restore && warned ))
  }
  check 'the same volume keeps its data across the releases and rollback' volume_measurement || true
  touch "$scratch/stop-witness"
  for child in "${scenario_children[@]:1}"; do wait "$child"; done
  scenario_children=("${scenario_children[0]}")
  check 'another app and all six daemons keep serving' witness_measurement || true
  check 'a second default rollback keeps the rejected version out' with_release_history release_does_not_restore_rejected_version || true
  if check 'another leader takes over during install and finishes the release' with_release_history release_replace_leader "$voter"; then
    check 'copy count and service stopped by hand survive rollback' with_release_history release_keeps_hand_changes || true
  else
    skip_check 'copy count and service stopped by hand survive rollback' 'the install under another leader did not complete'
  fi
  local release_diagnostic_stack=partial
  if check 'rollback restores the newest good version after the second service fails' with_release_history release_rolls_back_after_second_service_fails; then
    check 'rollback replaces a running release' with_release_history release_replaces_an_install_with_rollback || true
  else
    skip_check 'rollback replaces a running release' 'the partial stack did not reach its last good version'
  fi
}
