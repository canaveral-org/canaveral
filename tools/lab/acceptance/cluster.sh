#!/usr/bin/env bash
# Provision the installed cluster over an SSH command supplied by the lab.
set -Eeuo pipefail
step=initialization
trap 'printf "cluster: %s failed (line %d)\n" "$step" "$LINENO" >&2' ERR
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
  local count=$1 attempt errors result
  shift
  errors=$(mktemp "$CVL_TEST_TMP/retry.XXXXXXXX") || return
  for ((attempt = 1; attempt <= count; attempt++)); do
    if "$@" 2>"$errors"; then
      rm -f -- "$errors"; return
    else result=$?; fi
    if jq -Rse 'split("\n") | map(fromjson? | objects | .status | numbers) |
        any(. >= 400 and . < 500 and . != 409 and . != 412)' "$errors" >/dev/null; then
      break
    fi
    sleep 2
  done
  cat "$errors" >&2
  rm -f -- "$errors"
  return "$result"
}
services_active() {
  local address=$1 unit
  shift
  for unit in "$@"; do "$CVL_SSH" "$address" sudo -n systemctl is-active --quiet "$unit" || return; done
}
note() { printf '{"milestone":"%s","status":"pass"}\n' "$1" >>"${CVL_RESULTS:?}"; }
for address in "${nodes[@]}"; do
  step="stage the executable on $address"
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
step='install the seed and create the first operator'
"$CVL_SSH" "$seed" sudo -n "$base/canaverald" install --mode bootstrap --managed-mesh --network-config "$(network "$seed")" >/dev/null
services_active "$seed" canaveral-core.service canaveral-mesh.service
"$CVL_SSH" "$seed" sudo -n install -d -m 0700 -o canaveral-core "$base/operator"
openssl rand -hex 32 >"$CVL_TEST_TMP/bootstrap-password"
bash "${CVL_MASK:?}" <"$CVL_TEST_TMP/bootstrap-password"
"$CVL_SSH" "$seed" sudo -n -u canaveral-core sh -c 'umask 077; tee "$1" >/dev/null' sh "$base/operator/password" <"$CVL_TEST_TMP/bootstrap-password"
rm -f -- "$CVL_TEST_TMP/bootstrap-password"
account=$(cli setup --credential-file "$state/operator-setup.token" --password-file "$base/operator/password" \
  --recovery-key-file "$base/operator/recovery" --display-name 'Acceptance operator' | jq -er .id)
printf '%s\n' "$account" >"$CVL_TEST_TMP/operator-account"
cli login "$account" --password-file "$base/operator/password" >/dev/null
"$CVL_SSH" "$seed" sudo -n cat "$base/operator/session.json" >"$CVL_SESSION"
jq -er .token "$CVL_SESSION" | bash "$CVL_MASK"
note bootstrap

# The CLI accepts membership change documents from disk. Give every request a
# private remote file and destroy it after reading, including join offers.
# Only `tee` may read the document: any other ssh would swallow it.
request() {
  local file status
  file=$("$CVL_SSH" "$seed" sudo -n -u canaveral-core mktemp "$base/operator/request.XXXXXXXX" </dev/null) || return
  status=0
  if "$CVL_SSH" "$seed" sudo -n -u canaveral-core tee "$file" >/dev/null; then
    cli "$@" "$file" </dev/null || status=$?
  else
    status=$?
  fi
  "$CVL_SSH" "$seed" sudo -n -u canaveral-core rm -f -- "$file" </dev/null || return
  return "$status"
}
operator_cli() { cli "$@"; }
# shellcheck source=/dev/null
source "$(dirname "$0")/membership.sh"
join() {
  local address=$1 slot=$2 roles=$3 offer
  offer=$(request join-token create --name "acceptance-$slot" --roles-file <<<"$roles" | jq -er .joinString) || return
  printf '%s\n' "$offer" | bash "$CVL_MASK" || return
  # The offer is passed only on stdin and never goes to the result report.
  printf '%s\n' "$offer" | "$CVL_SSH" "$address" sudo -n -u canaveral-core "$installed" --output json join --system --name "acceptance-$slot" | jq -er .nodeId
}
seed_id=$("$CVL_SSH" "$seed" sudo -n jq -er .nodeId "$state/identity.json")
ids=("$seed_id")
for slot in 2 3; do
  address=${nodes[slot - 1]}
  step="enrol and activate control learner $slot"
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
step='wait for and promote both control learners'
retry 120 promotable
membership "$(jq -cn --argjson voters "$voters" '{Transition:{voters:$voters,departing:{}}}')"
settled_revision() {
  control_set | jq -ce --argjson expected "$voters" '
    select((.current.voterSets | length) == 1 and
      (.current.voterSets[0] | sort) == ($expected | sort) and .pending == null) |
    .current | {term,index,leader}'
}
roster=$(retry 60 settled_revision </dev/null)
note 'three control voters'
if [[ ${CVL_CHOICE:-} != J ]]; then
  renewal_ready() {
    "$CVL_SSH" "$1" sudo -n cat /run/canaveral-core/status.json </dev/null |
      jq -e --argjson expected "$roster" '
        .raftLeader.status == "known" and
        .renewalRosterPin.revision == $expected and
        .renewalRosterPin.membershipChanged == false' >/dev/null
  }
  # The initial single-voter roster must never be pinned. At this point no
  # workloads exist, and two voters can keep quorum during each restart.
  for slot in 2 3 1; do
    address=${nodes[slot - 1]}
    step="enable and verify the settled renewal roster on $address"
    "$CVL_SSH" "$address" sudo -n bash -euc '
      dir=/etc/systemd/system/service.d
      install -d "$dir"
      printf "[Service]\nEnvironment=CANAVERAL_CORE_ORDINARY_RENEWAL=true\n" >"$dir/80-acceptance-renewal.conf" # Remove the explicit opt-in when #862 lands.
      systemctl daemon-reload
      systemctl restart canaveral-core.service
    ' </dev/null
    retry 90 renewal_ready "$address" </dev/null
  done
  note 'ordinary renewal pinned on all three voters'
fi

step='create the acceptance organisation'
org=$(cli org create acceptance --self-owner | jq -er .organisation.id)
printf '%s\n' "$org" >"$CVL_TEST_TMP/org"
tenancy=$(jq -cn --arg org "$org" '{kind:"dedicated",organisationId:$org}')
default_budgets=$(jq -cn --argjson cpu "$((CVL_HOST_CPUS * 1000))" '
  {cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
  {permanent:($zero + {cpuMillicores:$cpu,memoryBytes:2147483648,diskBytes:1073741824}),
   ephemeral:$zero,headroom:$zero,failoverReserve:null,volumeBytes:1073741824}')
for slot in 4 5 6; do
  address=${nodes[slot - 1]}
  roles='["container","ingress","volume"]'
  budgets=$default_budgets
  if [[ ${CVL_CHOICE:-} == K ]]; then
    if ((slot == 4)); then
      roles='["container","ingress","vm","volume"]'
      budgets=$(jq -c '
        .permanent.cpuMillicores = 1000 |
        .permanent.memoryBytes = 1073741824 |
        .ephemeral += {cpuMillicores:2000,memoryBytes:536870912,diskBytes:536870912}
      ' <<<"$budgets")
    else
      # In K the service and the sandboxes must need the same machine.
      budgets=$(jq -c '.permanent = .ephemeral' <<<"$budgets")
    fi
  fi
  step="stage the container installer on $address"
  "$CVL_SSH" "$address" sudo -n "$base/canaverald" install --mode host-join --runtime containers --stage </dev/null >/dev/null
  step="enrol the container and volume host on $address"
  id=$(join "$address" "$slot" "$(jq -cn --argjson host "$roles" '{control:false,host:$host}')")
  ids+=("$id")
  step="activate the installed host on $address"
  "$CVL_SSH" "$address" sudo -n "$base/canaverald" install </dev/null >/dev/null
  retry 60 services_active "$address" canaveral-core.service canaveral-containerd.service canaveral-keeper.service canaveral-executor.service </dev/null
  # These CLI flags require files, so keep both private inside this guest lab.
  printf '%s\n' "$tenancy" | "$CVL_SSH" "$seed" sudo -n -u canaveral-core tee "$base/operator/tenancy" >/dev/null
  printf '%s\n' "$budgets" | "$CVL_SSH" "$seed" sudo -n -u canaveral-core tee "$base/operator/budgets" >/dev/null
  update_host() {
    local node version
    node=$(cli node show "$id") || return
    version=$(jq -er .version <<<"$node") || return
    cli node update "$id" --version "$version" --tenancy-file "$base/operator/tenancy" --budgets-file "$base/operator/budgets" >/dev/null
  }
  verify_host_capacity() {
    local node
    node=$(cli node show "$id") || return
    jq -e --argjson budget "$budgets" '.inventory as $inventory |
      ($budget.permanent.cpuMillicores + $budget.ephemeral.cpuMillicores + $budget.headroom.cpuMillicores) <= 1000 * $inventory.logicalCpus and
      ($budget.permanent.memoryBytes + $budget.ephemeral.memoryBytes + $budget.headroom.memoryBytes + 536870912) <= $inventory.memoryBytes and
      ($budget.permanent.diskBytes + $budget.ephemeral.diskBytes + $budget.headroom.diskBytes + $budget.volumeBytes) <= $inventory.disk.availableBytes' <<<"$node" >/dev/null || {
      jq -c '.inventory | {logicalCpus,memoryBytes,disk}' <<<"$node" >&2
      return 1
    }
  }
  step="verify the physical budget on $address"
  retry 30 verify_host_capacity </dev/null
  step="dedicate the host and set its budgets on $address"
  retry 60 update_host </dev/null
  cli node show "$id" | jq -e --arg org "$org" --argjson roles "$roles" '.cluster |
    (.roles.host | sort) == ($roles | sort) and
    .tenancy.organisationId == $org and .budgets.volumeBytes > 0' >/dev/null
  note "container host $slot"
done
hosts_ready() {
  cli node maintenance | jq -e '[.items[] | select(.host and (.notBack | length) == 0 and (.software.executor.version != null))] | length == 3' >/dev/null
}
step='wait for all three executors to report'
retry 150 hosts_ready </dev/null
paste <(printf '%s\n' "${nodes[@]}") <(printf '%s\n' "${ids[@]}") >"$CVL_TEST_TMP/nodes.tsv"
