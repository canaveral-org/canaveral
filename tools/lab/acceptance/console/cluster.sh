#!/usr/bin/env bash
# Install an independent control on each of the first addresses. The Console
# connects to the guest's HTTPS address. SSH is only for provisioning. The
# addresses after them become machines for containers of the first control.
set -Eeuo pipefail
step=initialization
trap 'printf "cluster: %s failed (line %d)\n" "$step" "$LINENO" >&2' ERR
umask 077
read -r -a nodes <<<"${CVL_NODES:?}"
base=/opt/cvl-console-trial
controls=("${nodes[@]:0:${CVL_CONTROL_NODES:?}}")
hosts=("${nodes[@]:${CVL_CONTROL_NODES}}")
for address in "${controls[@]}"; do
  step="install the control on $address"
  stage="$CVL_TEST_TMP/control-${address##*.}"
  mkdir -m 0700 "$stage"
  daemon=$CVL_DAEMON
  client=$CVL_CLI
  if [[ $CVL_CHOICE == clusters && $address == "${controls[1]}" ]]; then
    daemon="${RUNNER_TEMP:?}/canaverald-previous"
    client="$RUNNER_TEMP/canaveral-previous"
  fi
  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
    -subj "/CN=$address" -keyout "$stage/server.key" -out "$stage/server.csr" 2>/dev/null
  printf 'subjectAltName=IP:%s\nextendedKeyUsage=serverAuth\n' "$address" >"$stage/server.ext"
  openssl x509 -req -in "$stage/server.csr" -CA "$CVL_REGISTRY/ca.pem" -CAkey "$CVL_REGISTRY/ca.key" \
    -set_serial "${address##*.}" -days 2 -extfile "$stage/server.ext" -out "$stage/server.pem" 2>/dev/null
  bash "$CVL_MASK" <"$stage/server.key"
  guest() { "$CVL_SSH" "$address" sudo -n "$@"; }
  guest install -d -m 0755 "$base"
  guest tee "$base/canaverald" <"$daemon" >/dev/null
  guest chmod 0755 "$base/canaverald"
  # Use a readable directory but restrict access to the private key itself.
  guest install -m 0644 /dev/null "$base/server.pem"
  guest install -m 0600 /dev/null "$base/server.key"
  guest tee "$base/server.pem" <"$stage/server.pem" >/dev/null
  guest tee "$base/server.key" <"$stage/server.key" >/dev/null
  # Keep the TLS key root-only, independently of the account the installer
  # allocates. The TLS listener and its loopback upstream are in the same VM.
  internal=19441
  config=$(jq -cn --arg endpoint "127.0.0.1:$internal" --arg replica "$address:7101" \
    --arg enrolment "$address:7444" '{bind:$endpoint,replication_bind:$replica,enrolment_bind:$enrolment}')
  guest "$base/canaverald" install --mode bootstrap --managed-mesh --network-config "$config" >/dev/null
  guest systemctl is-active --quiet canaveral-core.service canaveral-mesh.service
  guest apt-get -qq -o Acquire::Retries=2 -o Acquire::http::Timeout=15 install -y --no-install-recommends socat >/dev/null
  guest systemd-run --quiet --unit=cvl-console-api --property=Restart=on-failure /usr/bin/socat \
    "OPENSSL-LISTEN:$CVL_PORT,bind=$address,cert=$base/server.pem,key=$base/server.key,verify=0,reuseaddr,fork" \
    "TCP:127.0.0.1:$internal"

  origin=https://$address:$CVL_PORT
  ca=$CVL_REGISTRY/ca.pem
  for ((attempt=1; attempt<=45; attempt++)); do
    status=$(curl --silent --max-time 2 --output /dev/null --write-out '%{http_code}' \
      --cacert "$ca" "$origin/api/v1/me") || status=000
    [[ $status != 401 ]] || break
    ((attempt < 45)) || { echo 'The installed control did not accept verified TLS.' >&2; exit 1; }
    sleep 1
  done
  guest cat /var/lib/canaveral-core/operator-setup.token >"$stage/setup"
  openssl rand -hex 32 >"$stage/password"
  bash "$CVL_MASK" <"$stage/setup"
  bash "$CVL_MASK" <"$stage/password"
  cli() {
    "$client" --output json --api "$origin" --ca-cert "$ca" --session-file "$stage/session.json" "$@"
  }
  cli setup --credential-file "$stage/setup" --password-file "$stage/password" \
    --recovery-key-file "$stage/recovery" --display-name 'Trial Operator' | jq -er .id >"$stage/account"
  cli login "$(cat "$stage/account")" --password-file "$stage/password" >/dev/null
  bash "$CVL_MASK" <"$stage/recovery"
  jq -er .token "$stage/session.json" | bash "$CVL_MASK"
  if [[ $CVL_CHOICE == clusters ]]; then
    name='Trial Current'
    [[ $address != "${controls[1]}" ]] || name='Trial Previous'
    installed=$(cli installation show | jq -er .version)
    cli installation rename "$name" --version "$installed" >/dev/null
    # This is the contract embedded in the binary installed in this guest.
    guest "$base/canaverald" --openapi >"$stage/openapi.json"
  fi
  cli cluster link | jq -er .link >"$stage/link"
  bash "$CVL_MASK" <"$stage/link"
  cli org create 'Trial Workshop' --self-owner | jq -er .organisation.id >"$stage/org"
  cli project --organisation "$(cat "$stage/org")" create 'Trial Project' | jq -er .id >"$stage/project"
  if [[ $CVL_CHOICE == trouble ]]; then
    openssl rand -hex 24 >"$stage/new-password"
    bash "$CVL_MASK" <"$stage/new-password"
  fi
  if [[ $CVL_CHOICE == accounts ]]; then
    cli org create 'Trial Invitation' --self-owner | jq -er .organisation.id >"$stage/other-org"
    cli member --organisation "$(cat "$stage/org")" create member | jq -er .setupCredential >"$stage/new-account"
    cli member --organisation "$(cat "$stage/other-org")" create member | jq -er .setupCredential >"$stage/invite"
    # The desktop session has no way to the command stream that masks them.
    for name in first-password new-password; do
      openssl rand -hex 24 >"$stage/$name"
      bash "$CVL_MASK" <"$stage/$name"
    done
    bash "$CVL_MASK" <"$stage/new-account"
    bash "$CVL_MASK" <"$stage/invite"
  fi
  printf '%s\n' "$origin" >"$stage/origin"
done

((${#hosts[@]})) || exit 0

# No container starts before the control renews what it hands out. A cluster
# with one control has the roster that it keeps from the start.
control=${controls[0]}
stage="$CVL_TEST_TMP/control-${control##*.}"
origin=$(cat "$stage/origin")
cli() {
  "$CVL_CLI" --output json --api "$origin" --ca-cert "$CVL_REGISTRY/ca.pem" --session-file "$stage/session.json" "$@"
}
on() { local address=$1; shift; "$CVL_SSH" "$address" sudo -n "$@" </dev/null; }
retry() {
  local count=$1 attempt
  shift
  for ((attempt=1; attempt<=count; attempt++)); do
    if "$@" >/dev/null 2>"$stage/retry.log"; then return; fi
    sleep 2
  done
  cat "$stage/retry.log" >&2
  return 1
}
step='turn on ordinary renewal'
on "$control" bash -euc '
  dir=/etc/systemd/system/canaveral-core.service.d
  install -d "$dir"
  printf "[Service]\nEnvironment=CANAVERAL_CORE_ORDINARY_RENEWAL=true\n" >"$dir/80-console-trial-renewal.conf"
  systemctl daemon-reload
  systemctl restart canaveral-core.service
'
renews() {
  on "$control" cat /run/canaveral-core/status.json |
    jq -e '.raftLeader.status == "known" and .renewalRosterPin.membershipChanged == false'
}
retry 60 renews
retry 30 cli whoami

roles='{"control":false,"host":["container","ingress","volume"]}'
printf '%s\n' "$roles" >"$stage/roles"
jq -cn --arg org "$(cat "$stage/org")" '{kind:"dedicated",organisationId:$org}' >"$stage/tenancy"
jq -cn --argjson cpu "$((${CVL_HOST_CPUS:?} * 1000))" '
  {cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
  {permanent:($zero + {cpuMillicores:$cpu,memoryBytes:2147483648,diskBytes:1073741824}),
   ephemeral:$zero,headroom:$zero,failoverReserve:null,volumeBytes:3221225472}' >"$stage/budgets"
for address in "${hosts[@]}"; do
  step="prepare the container machine $address"
  on "$address" env DEBIAN_FRONTEND=noninteractive apt-get -qq -o Acquire::Retries=2 -o Acquire::http::Timeout=15 \
    install -y --no-install-recommends iputils-arping conntrack nftables e2fsprogs mount util-linux >/dev/null
  on "$address" install -d -m 0755 "$base"
  "$CVL_SSH" "$address" sudo -n tee "$base/canaverald" <"$CVL_DAEMON" >/dev/null
  on "$address" chmod 0755 "$base/canaverald"
  on "$address" "$base/canaverald" install --mode host-join --runtime containers --stage >/dev/null
  step="join the container machine $address"
  name=trial-machine-${address##*.}
  offer=$(cli join-token create --name "$name" --roles-file "$stage/roles" | jq -er .joinString)
  printf '%s\n' "$offer" | bash "$CVL_MASK"
  # Only on stdin, and never in the report.
  id=$(printf '%s\n' "$offer" | "$CVL_SSH" "$address" sudo -n -u canaveral-core \
    /usr/lib/canaveral-core/canaverald --output json join --system --name "$name" | jq -er .nodeId)
  on "$address" "$base/canaverald" install >/dev/null
  active() {
    local unit
    for unit in core containerd keeper executor; do on "$address" systemctl is-active --quiet "canaveral-$unit.service" || return; done
  }
  retry 60 active
  step="give the container machine $address its room"
  update() {
    local version
    version=$(cli node show "$id" | jq -er .version) || return
    cli node update "$id" --version "$version" --tenancy-file "$stage/tenancy" --budgets-file "$stage/budgets"
  }
  retry 60 update
  step="wait for the container machine $address to report"
  reports() { cli node show "$id" | jq -e '.inventory.logicalCpus > 0 and .cluster.budgets.volumeBytes > 0'; }
  retry 90 reports
done
