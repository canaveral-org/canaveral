#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
# shellcheck source=/dev/null
source "$here/group-I.sh"

# The lab's network operator owns the secondary address. The guest's normal
# management address stays on the interface. When ownership changes the
# runner, which is on the bridge with both guests, rediscovers the neighbour.
assign_address() {
  timeout 10 "$CVL_SSH" "$1" sudo -n bash -euc '
    iface=$(ip -o -4 addr show to "$1/32" | awk "NR == 1 {print \$2}")
    [[ -n $iface ]]
    ip addr replace "$2/32" dev "$iface"
    cat "/sys/class/net/$iface/address"
  ' bash "$1" "$public_address" </dev/null
}
neighbour_is() {
  ip -j neigh show to "$public_address" dev cvlacc0 |
    jq -e --arg mac "$1" 'any(.[]; .lladdr == $mac)' >/dev/null
}
fixed_serial() {
  timeout 6 openssl s_client -connect "$public_address:443" -servername recovery.example.com \
    -CAfile "$CVL_REGISTRY/ca.pem" -verify_hostname recovery.example.com \
    -verify_return_error </dev/null 2>/dev/null | openssl x509 -noout -serial
}
move_claim() {
  ingress_write api --output json ingress operator move-hostname-address "$route" \
    --organisation "$org" --project "$project" --generation "$generation" \
    --from "$lost_node" --to "$target_node" --address "$public_address"
}
capture_move() { move_claim >"$scratch/move.out" 2>"$scratch/move.error"; }
move_report() { node "$here/diagnostics.mjs" --cli-refusal "$1" <"$scratch/move.error"; }
assign_silent_return_address() {
  timeout 10 "$CVL_SSH" "$lost_address" sudo -n bash -euc '
    iface=$(ip -o -4 addr show to "$1/32" | awk "NR == 1 {print \$2}")
    [[ -n $iface ]]
    # Listen for ARP on the management interface only for its own addresses.
    # Loopback keeps the moved address locally bindable without announcing it.
    sysctl -qw "net.ipv4.conf.$iface.arp_ignore=1"
    ip addr add "$2/32" dev lo
  ' bash "$lost_address" "$public_address" </dev/null
}
returned_without_listener() {
  timeout 10 "$CVL_SSH" "$lost_address" sudo -n bash -euc '
    ip -j -4 addr show dev lo | jq -e --arg ip "$1" \
      "any(.[].addr_info[]?; .local == \$ip and .prefixlen == 32)" >/dev/null
    listeners=$(ss -Hltn "( sport = :443 or sport = :80 )")
    [[ -z $listeners ]]
  ' bash "$public_address" </dev/null
}

ready_placement() {
  local hosts service
  hosts=$(printf '%s\n' "${host_nodes[@]}" | jq -Rsc 'split("\n") | map(select(length > 0))') || return
  for service in web api; do
    cli service show "$service" | jq -ce --argjson hosts "$hosts" --arg service "$service" '
      .generation as $generation |
      [.observed[] | select(.state == "ready" and .generation == $generation) | .replica] as $ready |
      {($service): [.replicaSteps[] | select(.remotePlacement.state == "placed") |
        .replica as $replica | select($ready | index($replica)) |
        .remotePlacement.nodeId as $node | ($hosts | index($node)) as $slot |
        select($slot != null) | {replica, node: "n\($slot + 4)"}]}
    ' || return
  done | jq -ces 'add'
}

# The refused move must leave the source alone. Every sample has to pass.
source_still_serves() {
  local sample
  # Ask the network again who owns the address.
  sudo -n ip neigh flush to "$public_address" dev cvlacc0 || return
  for sample in 1 2 3 4 5; do
    recovery_page "$public_address" && neighbour_is "$initial_mac" &&
      [[ $(fixed_serial) == "$initial_serial" ]] || return 1
    retry_read hostname_cli status "$route" | jq -e --arg node "$lost_node" --argjson generation "$generation" \
      '.nodes == [$node] and .generation == $generation' >/dev/null || return 1
    sleep 2
  done
  printf ' source_samples=%d source_serves=1' "$sample"
}

wait_for_spread() {
  placement=$(ready_placement) &&
    jq -e '(.web | map(.node) | unique | length) >= 2 and
           (.api | map(.node) | unique | length) >= 2' <<<"$placement" >/dev/null
}

scenario() {
  : "${CVL_POWER:?}"
  local -a addresses=() host_nodes=()
  local index address node lost_slot lost_address lost_node old_boot
  local target_index target_address target_node initial_mac target_mac initial_serial
  local public_address=172.30.57.50 service route generation txt
  local logfile=$scratch/https-visits counts_file=$scratch/counts
  local cut_at confirmed_at moved_at placement

  step='configure the local HTTPS authority on the installed control nodes'
  setup_authority
  for index in 4 5 6; do
    read -r address node < <(awk -v slot="$index" 'NR == slot {print $1, $2; exit}' "$CVL_TEST_TMP/nodes.tsv")
    addresses+=("$address")
    host_nodes+=("$node")
  done
  step='deploy the stack across at least two hosts per service'
  grant_ingress
  apply_recovery_stack
  wait_for 150 ready_stack
  if ! wait_for 25 wait_for_spread; then
    printf 'ready replica placement=%s\n' "${placement:-unavailable}" >&2
    return 1
  fi
  printf 'ready replica placement=%s\n' "$placement"

  step='select an ingress host running a service copy'
  for index in 0 1 2; do
    lost_slot=$((index + 4))
    lost_address=${addresses[index]}
    lost_node=${host_nodes[index]}
    if ready_on_returned_host | jq -e 'map(length) | add > 0' >/dev/null; then break; fi
  done
  ready_on_returned_host | jq -e 'map(length) | add > 0' >/dev/null
  target_index=$(((lost_slot - 3) % 3))
  target_address=${addresses[target_index]}
  target_node=${host_nodes[target_index]}

  step='publish only the fixed secondary address'
  initial_mac=$(assign_address "$lost_address")
  ingress_write api --output json ingress operator set-addresses "$lost_node" --address "$public_address" >/dev/null
  ingress_write api --output json ingress operator set-shared-web-listeners "$lost_node" \
    --address "$public_address" --port 80 --port 443 >/dev/null
  service=$(cli service show web | jq -er .id)
  route_spec "$service" recovery recovery.example.com >"$scratch/route"
  route=$(cat /proc/sys/kernel/random/uuid)
  ingress_write cli permanent route create "$route" --spec "$scratch/route" >/dev/null
  generation=$(ingress_write hostname_cli claim "$route" --generation 1 --node "$lost_node" | jq -er .generation)
  txt=$(hostname_cli txt "$route" | jq -ce --arg address "$public_address" \
    '{(.name):{TXT:[.value]},"recovery.example.com":{A:[$address]}}')
  outside_dns "$txt"
  wait_for 75 verified

  publication() {
    wait_for 120 recovery_page "$public_address" && wait_for 30 same_task_counts || return
    initial_serial=$(fixed_serial) && [[ -n $initial_serial ]] && neighbour_is "$initial_mac" || return
    printf 'services=2 ready_web=3 ready_api=2 addresses=1 tasks=%s placement=%s' "$(task_counts)" "$placement"
  }
  if ! check 'fixed HTTPS address serves the installed stack' publication; then
    skip_check 'a live source keeps its address' 'the initial HTTPS stack was not proven'
    skip_check 'the same address serves after confirmed host loss' 'the initial HTTPS stack was not proven'
    skip_check 'the moved address and all copies stay on surviving hosts' 'no host was powered off'
    return "$status"
  fi

  live_move_refused() {
    local result=0
    capture_move || result=$?
    move_report "$result"
    [[ $result == 5 && $(error_code <"$scratch/move.error") == hostname_address_source_unconfirmed ]] &&
      source_still_serves
  }
  if ! check 'a live source keeps its address' live_move_refused; then
    skip_check 'the same address serves after confirmed host loss' 'the live-source refusal was not proven'
    skip_check 'the moved address and all copies stay on surviving hosts' 'no host was powered off'
    return "$status"
  fi
  old_boot=$(timeout 8 "$CVL_SSH" "$lost_address" cat /proc/sys/kernel/random/boot_id </dev/null)
  [[ $old_boot =~ ^[0-9a-f-]{36}$ ]]
  node "$here/https-recovery.mjs" watch "$logfile" "$CVL_REGISTRY/ca.pem" recovery.example.com "$public_address" &
  record_visitor=$!
  saw_original() { [[ -s $logfile ]] && jq -e 'select(.ok)' "$logfile" >/dev/null; }
  wait_for 15 saw_original

  try_move() {
    local result=0 problem
    capture_move || result=$?
    if ((result == 0)); then return; fi
    problem=$(error_code <"$scratch/move.error") || problem=
    if [[ $result == 5 ]]; then
      case "$problem" in
        ingress_withdrawal_pending)
          saw_lease_wait=1; return 1
          ;;
        ingress_platform_unavailable | hostname_order_pending) return 1 ;;
      esac
    fi
    move_report "$result"
    return 2
  }
  replacement_ingress_ready() {
    hostname_cli status "$route" | jq -e --arg node "$target_node" --argjson generation "$generation" \
      '.nodes == [$node] and .readyNodes == [$node] and .generation == $generation' >/dev/null
  }
  restore_address() {
    local version moved=0 result wait_until saw_lease_wait=0
    bash "$CVL_POWER" off "$lost_slot" || return
    cut_at=$(date +%s%3N) || return
    version=$(retry_read api --output json node show "$lost_node" | jq -er .version) || return
    ingress_write api --output json node remove "$lost_node" --version "$version" --force >/dev/null || return
    confirmed_at=$(date +%s%3N) || return

    wait_until=$((SECONDS + 90))
    while ((SECONDS < wait_until)); do
      result=0
      try_move || result=$?
      if ((result == 0)); then
        moved=1; break
      fi
      ((result == 1)) || return 1
      sleep 2
    done
    if ((moved == 0)); then
      move_report 5
      return 1
    fi
    moved_at=$(date +%s%3N) || return
    target_mac=$(assign_address "$target_address") && [[ $target_mac != "$initial_mac" ]] || return
    sudo -n ip neigh flush to "$public_address" dev cvlacc0 || return
    wait_for 120 recovery_page "$public_address" && neighbour_is "$target_mac" || return
    [[ $(fixed_serial) == "$initial_serial" ]] || return
    wait_for 20 replacement_ingress_ready || return
    capture_move || {
      move_report "$?"; return 1
    }
    # Allow all requests started before the first answer to finish.
    sleep 5
    node "$here/https-recovery.mjs" move "$logfile" "$public_address" \
      "$cut_at" "$confirmed_at" "$moved_at" "$(date +%s%3N)" "$saw_lease_wait"
  }
  if ! check 'the same address serves after confirmed host loss' restore_address; then
    skip_check 'the moved address and all copies stay on surviving hosts' 'the address move check failed'
    return "$status"
  fi

  return_and_count() {
    local samples=0 running placed until
    survivors_replaced() {
      local counts
      counts=$(placed_counts_for web api) &&
        [[ ,$counts, == *",n$lost_slot:0,"* ]] &&
        awk -F'[:,]' '{for (i=2; i<=NF; i+=2) sum+=$i} END {exit sum != 5}' <<<"$counts" &&
        ready_stack
    }
    wait_for 120 survivors_replaced || return
    watch_counts >"$counts_file" &
    record_updater=$!
    bash "$CVL_POWER" on "$lost_slot" && wait_for 120 same_machine_ready &&
      assign_silent_return_address || return
    until=$((SECONDS + 100))
    while ((SECONDS < until)); do
      returned_without_listener && recovery_page "$public_address" && neighbour_is "$target_mac" || return
      running=$(task_counts) && placed=$(placed_counts_for web api) || return
      [[ $running == "$placed" && ,$running, == *",n$lost_slot:0,"* ]] || return
      samples=$((samples + 1))
      sleep 2
    done
    ((samples >= 10 && $(most_running) == 5)) &&
      awk -F'[:,]' -v source="n$lost_slot" '
        {for (i=1; i<NF; i+=2) if ($i == source && $(i+1) != "?") {
          seen++; if ($(i+1) != "0") duplicate = 1
        }}
        END {exit !(seen && !duplicate)}' "$counts_file" &&
      extra_copies "$lost_slot" 5 && survivors_replaced || return
    printf ' samples=%d source_tasks=0 most_running=5 source_listens=0' "$samples"
  }
  check 'the moved address and all copies stay on surviving hosts' return_and_count || true
}
