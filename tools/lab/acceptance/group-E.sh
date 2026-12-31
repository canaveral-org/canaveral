#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
keyfile() {
  local file=$1
  shift
  cli key create "acceptance-${file##*/}" --project-read "$@" | jq -er .token >"$file" && bash "${CVL_MASK:?}" <"$file"
}
page_gone() { ! page_answer; }
page_answer() { [[ $(visit /) == acceptance ]]; }
connect_refused() {
  local service=$1 port=$2 expected=$3 result=0 problem session
  shift 3
  session=$(connection_session) || return
  timeout 20 "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$session" --output json \
    connect --organisation "$org" --project "$project" "$service" "$port" --listen 19809 "$@" \
    >"$scratch/refused.out" 2>"$scratch/refused.err" || result=$?
  problem=$(error_code <"$scratch/refused.err") || return
  printf 'cli_exit=%d problem=%s' "$result" "$problem"
  [[ $result == 3 || $result == 4 ]] && [[ $problem == "$expected" ]] || return 1
}
external_connect() {
  local host
  wait_for 150 replicas_ready web 1 || return
  host=$(cli service show web | jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId') || return
  awk -v node="$host" 'NR >= 4 && $2 == node {found=1} END {exit !found}' "$CVL_TEST_TMP/nodes.tsv" || return 1
  connect web && wait_for 80 page_answer || return 1
  printf 'external_requests=1 distinct_cluster_nodes=2'
}
create_project_member() {
  local session=$1 assignment=$2 name=$3 member account
  local invitation=$session.invitation password=$session.password setup=$session.setup
  api --output json member --organisation "$org" create member >"$invitation" || return
  member=$(jq -er .member.id "$invitation") || return
  jq -er .setupCredential "$invitation" >"$setup" || return
  bash "${CVL_MASK:?}" <"$setup" || return
  openssl rand -hex 32 >"$password" && bash "$CVL_MASK" <"$password" || return
  account=$(CVL_SESSION="$session" api --output json setup --credential-file "$setup" --password-file "$password" --display-name "$name" | jq -er .id) || return
  CVL_SESSION="$session" api login "$account" --password-file "$password" >/dev/null || return
  jq -er .token "$session" | bash "$CVL_MASK" || return
  rm -f -- "$invitation" "$setup" "$password"
  api --output json member --organisation "$org" --project "$assignment" create member --organisation-member "$member" >/dev/null || return
  printf '%s\n' "$account" >"$session.account"
}

device_checks() (
  local status=0 listen=19810
  local session=$scratch/device-session.json outsider=$scratch/outsider.json context=$scratch/device-trial.json
  local member=$scratch/member-session.json
  local -a pids=() voters=("$CVL_PORT")
  device_cleanup() {
    local pid
    for pid in "${pids[@]}"; do
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    done
  }
  trap device_cleanup EXIT

  missing_history_member() {
    printf 'the ordinary project member was not created\n' >&2
    return 1
  }

  live_device() {
    local address slot=0 port local_tunnel sql another account
    wait_for 80 replicas_ready sql 1 || return
    # Port 19808 belongs to the distinct device used by the PostgreSQL check.
    if ! postgres_ready; then
      printf 'the other device PostgreSQL connection on port 19808 was not ready\n' >&2
      return 1
    fi
    sql=$(cli service show sql | jq -er .id) || return
    account=$(cat "$CVL_TEST_TMP/operator-account") || return
    another=$(api --output json project --organisation "$org" create "outside-${project}" | jq -er .id) || return
    create_project_member "$outsider" "$another" 'Other project member' || return
    operator_sign_in "$session" || return
    while read -r address _; do
      slot=$((slot + 1))
      ((slot <= 3)) || break
      ((slot != 1)) || continue
      port=$((CVL_PORT + 150 + slot))
      "$CVL_SSH" "$address" --forward "$port" "$CVL_PORT" </dev/null >"$scratch/device-voter-$slot.log" 2>&1 &
      pids+=("$!")
      wait_for 10 bash -c 'exec 3<>/dev/tcp/127.0.0.1/"$1"' bash "$port" || return
      voters+=("$port")
    done <"$CVL_TEST_TMP/nodes.tsv"
    [[ ${#voters[@]} == 3 ]] || return 1

    "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$session" --output json \
      connect --organisation "$org" --project "$project" "$sql" pg --listen "$listen" \
      </dev/null >"$scratch/device-listener.json" 2>"$scratch/device-listener.log" &
    local_tunnel=$!
    pids+=("$local_tunnel")
    connected_device() {
      kill -0 "$local_tunnel" 2>/dev/null &&
        jq -e --arg address "127.0.0.1:$listen" '.address == $address' "$scratch/device-listener.json" >/dev/null
    }
    wait_for 30 connected_device || return
    jq -cn --arg org "$org" --arg project "$project" --arg service "$sql" --arg account "$account" \
      --arg otherProject "$another" --arg session "$session" --arg admin "$CVL_SESSION" \
      --arg otherProjectMember "$outsider" --arg member "$member" --argjson listen "$listen" --args \
      '{org:$org, project:$project, service:$service, account:$account, otherProject:$otherProject,
        session:$session, admin:$admin, member:$member, otherProjectMember:$otherProjectMember, listen:$listen,
        voters:($ARGS.positional | map(tonumber))}' "${voters[@]}" >"$context" || return
    node "$here/client-device.mjs" remove "$context"
  }

  check 'device removal closes a connection through another voter' live_device || true
  if [[ -s $context.removed ]]; then
    check 'all voters refuse the removed device' node "$here/client-device.mjs" refused "$context" "$scratch/device-listener.log" || true
  else
    skip_check 'all voters refuse the removed device' 'no voter confirmed device removal'
  fi
  if [[ ! -s $member || ! -s $member.account ]]; then
    check 'connection history is private to the project and person' missing_history_member || true
  elif [[ -s $context.removed ]]; then
    check 'connection history is private to the project and person' node "$here/client-device.mjs" history "$context" || true
  else
    skip_check 'connection history is private to the project and person' 'no voter confirmed device removal'
  fi
  return "$status"
)
shown_app_visibility() {
  local service refused session=$scratch/member-session.json
  service=$(cli service show web | jq -er .id) || return
  create_project_member "$session" "$project" 'Acceptance member' || return

  # Use the known ID and port so refusals come from the server's connect
  # endpoint and cannot be explained by hiding the service from discovery.
  connect "$service" http && wait_for 80 page_answer || return
  refused=$(CVL_SESSION="$session" connect_refused "$service" http not_found) || return
  printf 'admin_hidden_marked=1 member_hidden_before="%s"\n' "$refused"

  cli app show "$service" --name 'Acceptance app' --description 'Verifies client access' --port http >/dev/null || return
  CVL_SESSION="$session" connect "$service" http && wait_for 80 page_answer || return
  refused=$(CVL_SESSION="$session" connect_refused "$service" admin client_port_closed) || return
  printf 'member_shown_marked=1 member_shown_unmarked="%s"\n' "$refused"

  cli app hide "$service" >/dev/null || return
  # The connection of the member that is still open has to end as well.
  wait_for 10 page_gone || return
  refused=$(CVL_SESSION="$session" connect_refused "$service" http not_found) || return
  printf 'member_open_connection_ended=1 member_hidden_after="%s"\n' "$refused"
  connect "$service" http && wait_for 80 page_answer || return
  printf 'admin_after_hide_marked=1\n'
}
permitted_key() {
  keyfile "$scratch/allowed" --client-connect && connect web http --key-file "$scratch/allowed" &&
    wait_for 80 page_answer || return 1
  printf 'external_requests=1'
}
refused_key() {
  keyfile "$scratch/denied" && connect_refused web http not_found --key-file "$scratch/denied"
}
postgres_ready() {
  PGCONNECT_TIMEOUT=3 psql -h 127.0.0.1 -p 19808 -U nobody -d postgres -Atqc 'select 1' >"$scratch/pg-ready" || return
  grep -qx 1 "$scratch/pg-ready"
}
postgres_connections() {
  local count=0 job slot concurrent=0 attempt
  local clients=()
  wait_for 150 replicas_ready sql 1 && connect sql pg && wait_for 100 postgres_ready || return 1
  for slot in 1 2 3 4; do
    PGAPPNAME=cvl-acceptance-parallel PGCONNECT_TIMEOUT=5 psql -h 127.0.0.1 -p 19808 -U nobody -d postgres \
      -Atqc 'select pg_sleep(10), pg_backend_pid()' >"$scratch/psql-$slot" 2>"$scratch/psql-$slot.log" &
    clients+=("$!")
  done
  for attempt in {1..20}; do
    concurrent=$(PGCONNECT_TIMEOUT=3 psql -h 127.0.0.1 -p 19808 -U nobody -d postgres -Atqc \
      "select count(*) from pg_stat_activity where application_name = 'cvl-acceptance-parallel' and state = 'active'") || break
    [[ $concurrent != 4 ]] || break
    sleep .25
  done
  for job in "${clients[@]}"; do if wait "$job"; then count=$((count + 1)); fi; done
  local unique
  unique=$(cat "$scratch"/psql-[1-4] | cut -d'|' -f2 | sort -u | wc -l)
  [[ $count == 4 && $unique == 4 && $concurrent == 4 ]] || return 1
  printf 'concurrent_connections=4 backend_processes=4'
}
scenario() {
  local web='httpd -p 8081 -h /www
    timeout 3 nc -w 2 127.0.0.1 8081 -e /bin/true </dev/null'
  # This is the first project in the disposable cluster's routed pool.
  local postgres='PATH=/bin:/usr/lib/postgresql/16/bin; export PATH
    mkdir -p /tmp/db /tmp/socket
    initdb --no-locale -E UTF8 --auth=trust -D /tmp/db >/dev/null
    printf "%s\n" "host postgres nobody 10.128.0.0/20 trust" >/tmp/db/pg_hba.conf
    exec postgres -D /tmp/db -h 0.0.0.0 -k /tmp/socket -p 5432'
  step='apply the web and PostgreSQL services'
  jq -cn --arg image "$CVL_IMAGE" --arg web "$web"$'\n'"$app_start" --arg sql "$postgres" '
    {stack:"connect",services:{
      web:{architecture:"x86_64",containers:{web:{image:$image,memory:"32MiB",command:["/bin/sh","-ec"],args:[$web],ports:{http:8080,admin:8081},clients:["http"]}}},
      sql:{architecture:"x86_64",containers:{sql:{image:$image,memory:"192MiB",command:["/bin/sh","-ec"],args:[$sql],ports:{pg:5432},clients:["pg"]}}}
    }}' >"$app"
  apply "$app" >/dev/null
  if check 'external cross-node connect' external_connect; then
    check 'unmarked port refused' connect_refused web admin client_port_closed || true
  else
    skip_check 'unmarked port refused' 'the web service did not prove its marked port and local admin listener were ready'
  fi
  if check 'project key with client:connect' permitted_key; then
    check 'project key without client:connect' refused_key || true
  else
    skip_check 'project key without client:connect' 'the same client did not connect with a permitted project key'
  fi
  check 'members reach only marked ports of shown apps' shown_app_visibility || true
  check 'concurrent PostgreSQL connections' postgres_connections || true
  device_checks || status=1
}
