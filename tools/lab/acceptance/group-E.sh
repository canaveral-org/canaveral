#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
keyfile() {
  local file=$1
  shift
  cli key create "acceptance-${file##*/}" --project-read "$@" | jq -er .token >"$file" && bash "${CVL_MASK:?}" <"$file"
}
page_answer() { [[ $(visit /) == acceptance ]]; }
connect_refused() {
  local service=$1 port=$2 result=0
  shift 2
  timeout 20 "$CVL_CLI" --api "http://127.0.0.1:$CVL_PORT" --session-file "$CVL_SESSION" --output json \
    connect --organisation "$org" --project "$project" "$service" "$port" --listen 19809 "$@" \
    >"$scratch/refused.out" 2>"$scratch/refused.err" || result=$?
  [[ $result == 3 || $result == 4 ]] || return 1
  printf 'cli_exit=%d' "$result"
}
external_connect() {
  local host
  host=$(cli service show web | jq -er '.replicaSteps[] | select(.remotePlacement.state == "placed") | .remotePlacement.nodeId') || return
  awk -v node="$host" 'NR >= 4 && $2 == node {found=1} END {exit !found}' "$CVL_TEST_TMP/nodes.tsv" || return 1
  connect web && wait_for 80 page_answer || return 1
  printf 'external_requests=1 distinct_cluster_nodes=2'
}
permitted_key() {
  keyfile "$scratch/allowed" --client-connect && connect web http --key-file "$scratch/allowed" &&
    wait_for 80 page_answer || return 1
  printf 'external_requests=1'
}
refused_key() {
  keyfile "$scratch/denied" && connect_refused web http --key-file "$scratch/denied"
}
postgres_ready() {
  PGCONNECT_TIMEOUT=3 psql -h 127.0.0.1 -p 19808 -U nobody -d postgres -Atqc 'select 1' >"$scratch/pg-ready"
  grep -qx 1 "$scratch/pg-ready"
}
postgres_connections() {
  local count=0 job slot
  local clients=()
  connect sql pg && wait_for 100 postgres_ready || return 1
  for slot in 1 2 3 4; do
    PGCONNECT_TIMEOUT=5 psql -h 127.0.0.1 -p 19808 -U nobody -d postgres \
      -Atqc 'select pg_sleep(2), pg_backend_pid()' >"$scratch/psql-$slot" 2>"$scratch/psql-$slot.log" &
    clients+=("$!")
  done
  for job in "${clients[@]}"; do if wait "$job"; then count=$((count + 1)); fi; done
  local unique
  unique=$(cat "$scratch"/psql-[1-4] | cut -d'|' -f2 | sort -u | wc -l)
  [[ $count == 4 && $unique == 4 ]] || return 1
  printf 'concurrent_connections=4 backend_processes=4'
}
scenario() {
  local postgres='PATH=/bin:/usr/lib/postgresql/16/bin; export PATH; mkdir -p /tmp/db /tmp/socket; initdb --no-locale -E UTF8 --auth=trust -D /tmp/db >/dev/null; exec postgres -D /tmp/db -h 0.0.0.0 -k /tmp/socket -p 5432'
  jq -cn --arg image "$CVL_IMAGE" --arg web "$app_start" --arg sql "$postgres" '
    {stack:"connect",services:{
      web:{architecture:"x86_64",containers:{web:{image:$image,memory:"32MiB",command:["/bin/sh","-ec"],args:[$web],ports:{http:8080,admin:8081},clients:["http"]}}},
      sql:{architecture:"x86_64",containers:{sql:{image:$image,memory:"192MiB",command:["/bin/sh","-ec"],args:[$sql],ports:{pg:5432},clients:["pg"]}}}
    }}' >"$app"
  apply "$app" >/dev/null
  check 'external cross-node connect' external_connect || true
  check 'unmarked port refused' connect_refused web admin || true
  check 'project key with client:connect' permitted_key || true
  check 'project key without client:connect' refused_key || true
  check 'concurrent PostgreSQL connections' postgres_connections || true
}
