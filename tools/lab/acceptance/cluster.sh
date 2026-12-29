#!/usr/bin/env bash
# Provision the installed cluster over an SSH command supplied by the lab.
set -Eeuo pipefail
trap 'printf "{\"preflight\":\"cluster script\",\"status\":\"fail\",\"line\":%d}\n" "$LINENO" >>"$CVL_RESULTS"' ERR
umask 077
: "${CVL_SSH:?}" "${CVL_NODES:?}" "${CVL_TEST_TMP:?}" "${CVL_DAEMON:?}" "${CVL_CLI:?}" "${CVL_SESSION:?}" "${CVL_PORT:?}"
read -r -a nodes <<<"$CVL_NODES"
[[ ${#nodes[@]} == 6 ]]
seed=${nodes[0]}
base=/opt/cvl-acceptance
installed=/usr/lib/canaveral-core/canaverald
state=/var/lib/canaveral-core
cli() {
  "$CVL_SSH" "$seed" sudo -n -u canaveral-core "$base/canaveral" --output json \
    --api "http://127.0.0.1:$CVL_PORT" --session-file "$base/operator/session.json" "$@"
}
retry() {
  local count=$1
  shift
  for ((attempt=1; attempt<=count; attempt++)); do
    if "$@"; then return; fi
    sleep 2
  done
  return 1
}
services_active() {
  local address=$1 unit
  shift
  for unit in "$@"; do "$CVL_SSH" "$address" sudo -n systemctl is-active --quiet "$unit" || return; done
}
note() { printf '{"milestone":"%s","status":"pass"}\n' "$1" >>"${CVL_RESULTS:?}"; }
for address in "${nodes[@]}"; do
  "$CVL_SSH" "$address" sudo -n install -d -m 0755 "$base"
  "$CVL_SSH" "$address" sudo -n tee "$base/canaverald" <"$CVL_DAEMON" >/dev/null
  "$CVL_SSH" "$address" sudo -n chmod 0755 "$base/canaverald"
done
"$CVL_SSH" "$seed" sudo -n tee "$base/canaveral" <"$CVL_CLI" >/dev/null
"$CVL_SSH" "$seed" sudo -n chmod 0755 "$base/canaveral"
network() {
  jq -cn --arg api "127.0.0.1:$CVL_PORT" --arg raft "$1:7101" --arg enrolment "$1:7444" \
    '{bind:$api,replication_bind:$raft,enrolment_bind:$enrolment}'
}
"$CVL_SSH" "$seed" sudo -n "$base/canaverald" install --mode bootstrap --managed-mesh --network-config "$(network "$seed")" >/dev/null
services_active "$seed" canaveral-core.service canaveral-mesh.service
"$CVL_SSH" "$seed" sudo -n install -d -m 0700 -o canaveral-core "$base/operator"
"$CVL_SSH" "$seed" sudo -n -u canaveral-core sh -c 'umask 077; openssl rand -hex 32 > "$1"' sh "$base/operator/password"
account=$(cli setup --credential-file "$state/operator-setup.token" --password-file "$base/operator/password" \
  --recovery-key-file "$base/operator/recovery" --display-name 'Acceptance operator' | jq -er .id)
cli login "$account" --password-file "$base/operator/password" >/dev/null
"$CVL_SSH" "$seed" sudo -n cat "$base/operator/session.json" >"$CVL_SESSION"
note bootstrap

# The CLI accepts membership change documents from disk. Give every request a
# private remote file and destroy it after reading, including join offers.
request() {
  local file status
  file=$("$CVL_SSH" "$seed" sudo -n -u canaveral-core mktemp "$base/operator/request.XXXXXXXX")
  "$CVL_SSH" "$seed" sudo -n -u canaveral-core tee "$file" >/dev/null
  status=0
  cli "$@" "$file" || status=$?
  "$CVL_SSH" "$seed" sudo -n -u canaveral-core rm -f -- "$file"
  return "$status"
}
control_set() { cli node control-set; }
revision() { jq -ce '.current | {term,index,leader}'; }
member_request() { request --operation-id "$1" node membership <<<"$2"; }
membership() {
  local change=$1 operation rev control prepare action applied checkpoint _pass
  operation=$(cat /proc/sys/kernel/random/uuid)
  control=$(retry 30 control_set)
  rev=$(revision <<<"$control")
  prepare=$(jq -cn --argjson rev "$rev" --argjson change "$change" '{action:"prepare",expectedRevision:$rev,change:$change}')
  retry 15 member_request "$operation" "$prepare" >/dev/null
  for _pass in {1..70}; do
    if control=$(control_set); then
      checkpoint=$(jq -c '.pending.checkpointRequired // empty' <<<"$control")
      if [[ -n $checkpoint ]]; then
        action=$(jq -cn --argjson position "$checkpoint" '{action:"archive",position:$position}')
        member_request "$operation" "$action" >/dev/null || true
      else
        rev=$(jq -c --argjson rev "$rev" '.pending.jointRevision // $rev' <<<"$control")
        action=$(jq -cn --argjson rev "$rev" '{action:"apply", expectedRevision:$rev}')
        if applied=$(member_request "$operation" "$action") && jq -e '.position and .withdrawn != true' <<<"$applied" >/dev/null; then
          return
        fi
      fi
    fi
    sleep 2
  done
  return 1
}
join() {
  local address=$1 slot=$2 roles=$3 offer
  offer=$(request join-token create --name "acceptance-$slot" --roles-file <<<"$roles" | jq -er .joinString)
  # The offer is passed only on stdin and never goes to the result report.
  printf '%s\n' "$offer" | "$CVL_SSH" "$address" sudo -n -u canaveral-core "$installed" --output json join --system --name "acceptance-$slot" | jq -er .nodeId
}
seed_id=$("$CVL_SSH" "$seed" sudo -n jq -er .nodeId "$state/identity.json")
ids=("$seed_id")
for slot in 2 3; do
  address=${nodes[slot-1]}
  "$CVL_SSH" "$address" sudo -n "$base/canaverald" install --mode control-join --managed-mesh --stage --network-config "$(network "$address")" >/dev/null
  id=$(join "$address" "$slot" '{"control":false,"host":[]}')
  ids+=("$id")
  version=$(cli node show "$id" | jq -er .version)
  request node update "$id" --version "$version" --roles-file <<<'{"control":true,"host":[]}' >/dev/null
  change=$("$CVL_SSH" "$address" sudo -n -u canaveral-core "$installed" --output json control-request --system \
    --replication-address "$address:7101" --enrolment-address "$address:7444")
  membership "$change"
  "$CVL_SSH" "$address" sudo -n "$base/canaverald" install >/dev/null
  services_active "$address" canaveral-core.service canaveral-mesh.service
  note "control learner $slot"
done
voters=$(printf '%s\n' "${ids[@]}" | jq -Rsc 'split("\n")[:-1]')
promotable() {
  control_set | jq -e --arg seed "$seed_id" --argjson voters "$voters" \
    '([.progress[] | select(.promotionBlocker == null) | .nodeId]) as $ready | (($voters - [$seed]) - $ready | length) == 0' >/dev/null
}
retry 90 promotable
membership "$(jq -cn --argjson voters "$voters" '{Transition:{voters:$voters,departing:{}}}')"
control_set | jq -e --argjson expected "$voters" '(.current.voterSets | length) == 1 and (.current.voterSets[0] | sort) == ($expected | sort) and .pending == null' >/dev/null
note 'three control voters'

org=$(cli org create acceptance --self-owner | jq -er .id)
printf '%s\n' "$org" >"$CVL_TEST_TMP/org"
tenancy=$(jq -cn --arg org "$org" '{kind:"dedicated",organisationId:$org}')
budgets=$(jq -cn '{cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero | {permanent:($zero + {cpuMillicores:2000,memoryBytes:2147483648,diskBytes:1073741824}),ephemeral:$zero,headroom:$zero,failoverReserve:null,volumeBytes:1073741824}')
for slot in 4 5 6; do
  address=${nodes[slot-1]}
  "$CVL_SSH" "$address" sudo -n "$base/canaverald" install --mode host-join --runtime containers --stage >/dev/null
  id=$(join "$address" "$slot" '{"control":false,"host":["container","ingress"]}')
  ids+=("$id")
  "$CVL_SSH" "$address" sudo -n "$base/canaverald" install >/dev/null
  services_active "$address" canaveral-core.service canaveral-containerd.service canaveral-keeper.service canaveral-executor.service
  # These CLI flags require files, so keep both private inside this guest lab.
  printf '%s\n' "$tenancy" | "$CVL_SSH" "$seed" sudo -n -u canaveral-core tee "$base/operator/tenancy" >/dev/null
  printf '%s\n' "$budgets" | "$CVL_SSH" "$seed" sudo -n -u canaveral-core tee "$base/operator/budgets" >/dev/null
  update_host() {
    local version
    version=$(cli node show "$id" | jq -er .version) || return
    cli node update "$id" --version "$version" --tenancy-file "$base/operator/tenancy" --budgets-file "$base/operator/budgets" >/dev/null
  }
  retry 15 update_host
  note "container host $slot"
done
hosts_ready() {
  cli node maintenance | jq -e '[.items[] | select(.host and (.notBack | length) == 0 and (.software.executor.version != null))] | length == 3' >/dev/null
}
retry 90 hosts_ready
paste <(printf '%s\n' "${nodes[@]}") <(printf '%s\n' "${ids[@]}") >"$CVL_TEST_TMP/nodes.tsv"
