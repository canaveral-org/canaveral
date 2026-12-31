#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
# shellcheck source=/dev/null
source "$here/group-F.sh"
# shellcheck source=/dev/null
source "$here/container-counts.sh"

recovery_page() {
  [[ $(curl --fail --silent --max-time 4 --cacert "$CVL_REGISTRY/ca.pem" --resolve "recovery.example.com:443:$1" https://recovery.example.com/cgi-bin/page) == api-online ]]
}
ready_stack() { replicas_ready web 3 && replicas_ready api 2; }

apply_recovery_stack() {
  local web_program='exec httpd -f -p 8080 -h /www'
  local api_program='mkdir -p /tmp/www; printf "api-online\n" >/tmp/www/backend; exec httpd -f -p 8080 -h /tmp/www'
  jq -cn --arg image "$CVL_IMAGE" --arg web "$web_program" --arg api "$api_program" '
    [{name:"web",copies:3,cpu:"0.2",script:$web},{name:"api",copies:2,cpu:"0.15",script:$api}] |
    map({key:.name,value:{architecture:"x86_64",replicas:.copies,containers:{http:{
      image:$image,cpu:.cpu,memory:"32MiB",command:["/bin/sh","-ec"],args:[.script],ports:{http:8080}
    }}}}) | {stack:"https-rejoin",services:from_entries}' >"$app" || return
  apply "$app" >/dev/null
}

hosts_serving() {
  local address
  for address in "${addresses[@]}"; do recovery_page "$address" || return; done
}
show_pages() {
  local address path
  # The first page needs no other service.
  for address in "${addresses[@]}"; do
    for path in index.html cgi-bin/page; do
      printf '%s answers %s: ' "$address" "$path" >&2
      curl --silent --show-error --max-time 4 --write-out ' (HTTP %{http_code})\n' --cacert "$CVL_REGISTRY/ca.pem" \
        --resolve "recovery.example.com:443:$address" "https://recovery.example.com/$path" 2>&1 | tail -n 3 >&2 || true
    done
  done
}
same_task_counts() {
  local running placed
  running=$(task_counts) && placed=$(placed_counts_for web api) &&
    [[ $running == "$placed" ]] &&
    awk -F'[:,]' '{for (i=2; i<=NF; i+=2) sum+=$i} END {exit sum != 5}' <<<"$running"
}

same_machine_ready() {
  local boot_id
  boot_id=$(timeout 8 "$CVL_SSH" "$lost_address" cat /proc/sys/kernel/random/boot_id </dev/null) &&
    [[ $boot_id =~ ^[0-9a-f-]{36}$ && $boot_id != "$old_boot" ]] &&
    timeout 8 "$CVL_SSH" "$lost_address" sudo -n bash -ec '
      for unit in canaveral-containerd canaveral-core canaveral-executor; do
        systemctl is-active --quiet "$unit.service"
      done
    ' </dev/null
}
ready_on_returned_host() {
  local service
  for service in web api; do
    cli service show "$service" | jq -ce --arg node "$lost_node" '
      .generation as $generation |
      [.observed[] | select(.state == "ready" and .generation == $generation) | .replica] as $ready |
      [.replicaSteps[] | select(.remotePlacement.state == "placed" and .remotePlacement.nodeId == $node) |
        .replica | select(. as $slot | $ready | index($slot))] | unique' || return
  done | jq -cs '.'
}

# Five copies exist, so a sixth container is a copy that runs twice. The hosts
# are counted from the moment the power returns. One that boots says "?".
watch_counts() {
  local address slot count line
  while :; do
    line=
    for slot in 4 5 6; do
      address=${addresses[slot - 4]}
      count=$(running_tasks "$address" 2>/dev/null) && [[ $count =~ ^[0-9]+$ ]] || count='?'
      line+="${line:+,}n$slot:$count"
    done
    printf '%s\n' "$line"
    sleep 1
  done
}
most_running() {
  awk -F'[:,]' '{sum=0; for (i=2; i<=NF; i+=2) if ($i != "?") sum+=$i; if (sum > most) most=sum} END {print most+0}' "$counts_file"
}

# The surviving hosts keep exactly their copies. They are judged apart, because
# a host that boots hides a sixth container from the total.
extra_copies() { # LOST_SLOT MOST_ON_SURVIVORS
  awk -F'[:,]' -v lost="n$1" -v most="$2" '{sum=0; blind=0
    for (i=1; i<NF; i+=2) if ($i != lost) {if ($(i+1) == "?") blind=1; else sum+=$(i+1)}
    if (sum > most) extra++; if (blind) unread++; else seen++}
    END {printf "extra=%d survivors_unreadable=%d", extra, unread
      exit !(!extra && seen >= 30 && unread <= seen)}' "$counts_file"
}

returned_with_copies() {
  local counts
  counts=$(ready_on_returned_host) &&
    [[ $counts == "$old_copies" ]] &&
    ready_stack && same_task_counts
}

scenario() {
  : "${CVL_POWER:?}"
  local address node index slot service txt dns route generation
  local lost_slot lost_address lost_node old_boot old_copies loss_started loss_ended boot_started
  local visitor cut_done lost_copies counts_file=$scratch/counts rejoined_ok=0
  local -a addresses=() host_nodes=() claim_nodes=() ordered=()
  local logfile=$scratch/https-visits
  step='configure the local HTTPS authority on the installed control nodes'
  setup_authority
  for index in 0 1 2; do
    slot=$((index + 4))
    read -r address node < <(awk -v slot="$slot" 'NR == slot {print $1, $2; exit}' "$CVL_TEST_TMP/nodes.tsv")
    addresses+=("$address")
    host_nodes+=("$node")
    claim_nodes+=(--node "$node")
    ingress_write api --output json ingress operator set-addresses "$node" --address "$address" >/dev/null
    ingress_write api --output json ingress operator set-shared-web-listeners "$node" --address "$address" --port 80 --port 443 >/dev/null
  done
  step='deploy web and API together from a stack and publish HTTPS'
  grant_ingress
  apply_recovery_stack
  service=$(cli service show web | jq -er .id)
  route_spec "$service" recovery recovery.example.com >"$scratch/route"
  route=$(cat /proc/sys/kernel/random/uuid)
  ingress_write cli permanent route create "$route" --spec "$scratch/route" >/dev/null
  generation=$(ingress_write hostname_cli claim "$route" --generation 1 "${claim_nodes[@]}" | jq -er .generation)
  dns=$(printf '%s\n' "${addresses[@]}" | jq -Rsc 'split("\n")[:-1]')
  txt=$(hostname_cli txt "$route" | jq -ce --argjson addresses "$dns" '{(.name):{TXT:[.value]},"recovery.example.com":{A:$addresses}}')
  outside_dns "$txt"
  wait_for 75 verified

  publication() {
    wait_for 150 ready_stack || return
    if ! wait_for 120 hosts_serving; then
      show_pages; return 1
    fi
    wait_for 30 same_task_counts || return
    printf 'services=2 ready_web=3 ready_api=2 answering_addresses=3 tasks=%s' "$(task_counts)"
  }
  if ! check 'published HTTPS calls the API from the installed stack' publication; then
    skip_check 'HTTPS answers on surviving addresses during a 130-second power cut' 'the initial HTTPS stack was not proven'
    skip_check 'the same host rejoins and serves HTTPS with its original copies' 'no host was powered off'
    skip_check 'five copies run without duplicates after the host returns' 'no host was powered off'
    return "$status"
  fi

  step='choose a worker that runs one copy of each service'
  for index in 0 1 2; do
    lost_slot=$((index + 4))
    lost_address=${addresses[index]}
    lost_node=${host_nodes[index]}
    old_copies=$(ready_on_returned_host)
    if jq -e 'map(length) == [1,1]' <<<"$old_copies" >/dev/null; then break; fi
  done
  jq -e 'map(length) == [1,1]' <<<"$old_copies" >/dev/null
  lost_copies=2
  old_boot=$(timeout 8 "$CVL_SSH" "$lost_address" cat /proc/sys/kernel/random/boot_id </dev/null)
  [[ $old_boot =~ ^[0-9a-f-]{36}$ ]]
  ordered=("$lost_address")
  for address in "${addresses[@]}"; do
    if [[ $address != "$lost_address" ]]; then ordered+=("$address"); fi
  done
  node "$here/https-recovery.mjs" watch "$logfile" "$CVL_REGISTRY/ca.pem" recovery.example.com "${ordered[@]}" &
  visitor=$!
  record_visitor=$visitor
  prefers_lost() {
    [[ -s $logfile ]] && jq -e --arg host "$lost_address" '
      select(.visitor == "any" and .ok and .answeredBy == $host)' "$logfile" >/dev/null
  }
  wait_for 15 prefers_lost
  # The same visitors before the outage, to compare with.
  sleep 20

  step='cut power without draining or removing the host'
  loss_started=$(date +%s%3N)
  bash "$CVL_POWER" off "$lost_slot"
  cut_done=$(date +%s%3N)
  sleep 130
  loss_ended=$(date +%s%3N)
  step='count the copies on the surviving hosts before power returns'
  surviving_copies() {
    local address count total=0
    for address in "${ordered[@]:1}"; do
      count=$(running_tasks "$address") && [[ $count =~ ^[0-9]+$ ]] || return
      total=$((total + count))
    done
    ((total == 5 - lost_copies))
  }
  wait_for 5 surviving_copies
  watch_counts >"$counts_file" &
  record_updater=$!
  step='restore power and observe automatic rejoin'
  boot_started=$(date +%s%3N)
  bash "$CVL_POWER" on "$lost_slot"
  rejoin() {
    wait_for 120 same_machine_ready || return
    printf 'machine_ready_ms=%d\n' "$(($(date +%s%3N) - boot_started))"
    same_address_serving() {
      hostname_cli status "$route" | jq -e --arg node "$lost_node" '.readyNodes | index($node)' >/dev/null &&
        recovery_page "$lost_address"
    }
    if ! wait_for 120 same_address_serving; then
      printf 'ready to serve HTTPS: ' >&2
      hostname_cli status "$route" | jq -c '.readyNodes | length' >&2 || true
      show_pages
      return 1
    fi
    printf 'https_ready_ms=%d\n' "$(($(date +%s%3N) - boot_started))"
    wait_for 120 returned_with_copies || return
    printf 'copies_ready_ms=%d returned_web_api_slots=%s\n' "$(($(date +%s%3N) - boot_started))" "$old_copies"
    node "$here/https-recovery.mjs" return "$logfile" "$lost_address" "$boot_started" "$(date +%s%3N)" "${addresses[@]}"
  }
  if check 'the same host rejoins and serves HTTPS with its original copies' rejoin; then rejoined_ok=1; fi
  check 'HTTPS answers on surviving addresses during a 130-second power cut' \
    node "$here/https-recovery.mjs" loss "$logfile" "$lost_address" "$loss_started" "$cut_done" "$loss_ended" "${addresses[@]}" || true
  if ((rejoined_ok)); then
    # A host that starts its old copies again can also start one that control has
    # moved. The count covers the return and 100 more seconds, longer than the
    # lease of a start.
    no_duplicates() {
      local samples=0 unanswered=0 until=$((SECONDS + 100)) running placed
      while ((SECONDS < until)); do
        if ! running=$(task_counts); then
          printf 'containers=unreadable samples=%d' "$samples"
          return 1
        fi
        if placed=$(placed_counts_for web api); then
          if [[ $running != "$placed" ]]; then
            printf 'running=%s placed=%s samples=%d' "$running" "$placed" "$samples"
            return 1
          fi
          samples=$((samples + 1))
        else
          unanswered=$((unanswered + 1))
        fi
        sleep 2
      done
      printf 'samples=%d control_unanswered=%d ' "$samples" "$unanswered"
      ((samples >= 10 && unanswered <= samples)) && wait_for 5 returned_with_copies &&
        kill -0 "$record_updater" 2>/dev/null || return 1
      printf 'most_running=%d counts_since_power=%d ' "$(most_running)" "$(wc -l <"$counts_file")"
      extra_copies "$lost_slot" "$((5 - lost_copies))" && (($(most_running) == 5))
    }
    check 'five copies run without duplicates after the host returns' no_duplicates || true
  else
    skip_check 'five copies run without duplicates after the host returns' 'the original host did not prove its copies had returned'
  fi
}
