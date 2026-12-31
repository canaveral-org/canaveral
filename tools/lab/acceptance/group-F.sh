#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
hostname_cli() { api --output json ingress project --organisation "$org" --project "$project" hostname "$@"; }
ingress_write() {
  local operation attempt status=0 problem error
  operation=$(cat /proc/sys/kernel/random/uuid) || return
  error=$(mktemp "$scratch/ingress-write.XXXXXXXX") || return
  for attempt in 1 2 3 4; do
    if "$@" --operation-id "$operation" 2>"$error"; then
      rm -f -- "$error"
      return
    else status=$?; fi
    problem=$(error_code <"$error") || break
    [[ $problem == outcome_unknown ]] || break
    wait_for_control 45 || break
  done
  cat "$error" >&2
  rm -f -- "$error"
  return "$status"
}
grant_ingress() {
  local member
  member=$(cli member list | jq -er '.items[0].id') || return
  ingress_write api --output json ingress project --organisation "$org" --project "$project" grant "$member" >/dev/null
}
outside_dns() {
  curl --fail --silent --max-time 5 --data "$1" http://127.0.0.1:9000/dns >/dev/null
}
setup_authority() {
  local address index=0
  local wrapping=$scratch/wrapping
  openssl rand 32 >"$wrapping" || return
  for address in $CVL_NODES; do
    index=$((index + 1))
    ((index <= 3)) || break
    "$CVL_SSH" "$address" sudo -n bash -euc '
      base=/var/lib/canaveral-core/hostname-wrapping-key
      umask 077
      cat >"$base"
      chown canaveral-core "$base"
      cp /etc/canaveral-core/config.json /tmp/acceptance-config
      jq ". + {acme_directory:\"https://authority.example.com:14000/directory\",acme_accept_terms:true}" \
        /tmp/acceptance-config >/etc/canaveral-core/config.json
      rm -f /tmp/acceptance-config
      grep -Fqx "172.30.57.1 authority.example.com" /etc/hosts || printf "172.30.57.1 authority.example.com\n" >>/etc/hosts
      short_name=$(hostname)
      getent -s files hosts "$short_name" >/dev/null ||
        printf "127.0.1.1 %s\n" "$short_name" >>/etc/hosts
      ln -sf /etc/canaveral-core/acceptance-resolv.conf /etc/resolv.conf
      printf "nameserver 172.30.57.1\n" >/etc/canaveral-core/acceptance-resolv.conf
      # The daemon does not run as root and must be able to read it.
      chmod 0644 /etc/canaveral-core/acceptance-resolv.conf
      runuser -u canaveral-core -- cat /etc/resolv.conf >/dev/null
      systemctl restart canaveral-core.service
    ' <"$wrapping" || return
    wait_for_control 60 || return
  done
  rm -f "$wrapping"
}
route_spec() {
  jq -cn --arg service "$1" --arg name "$2" --arg hostname "${3:-acceptance.example.com}" '{schemaVersion:1,name:$name,workload:{kind:"route",
    config:{listener:{kind:"https",hostname:$hostname},backend:{kind:"service",serviceId:$service,port:"http"},audience:"public"}}}'
}
https_answer() {
  curl --fail --silent --max-time 4 --cacert "$CVL_REGISTRY/ca.pem" \
    --resolve "acceptance.example.com:443:$host_address" https://acceptance.example.com/
}
serial() {
  timeout 6 openssl s_client -connect "$host_address:443" -servername acceptance.example.com -CAfile "$CVL_REGISTRY/ca.pem" \
    -verify_return_error </dev/null 2>/dev/null | openssl x509 -noout -serial
}
renewal() {
  local first current attempt after=0
  wait_for 150 replicas_ready web 2 || return
  wait_for 150 page_secure || return
  first=$(serial) || return
  for ((attempt = 1; attempt <= 330; attempt++)); do
    [[ $(https_answer) == acceptance ]] || {
      printf 'requests=%d failures=1' "$attempt"; return 1
    }
    current=$(serial) || return
    # Go on with the new certificate for a while, it could be the broken one.
    if [[ $current != "$first" ]]; then after=$((after + 1)); fi
    if ((after == 20)); then
      printf 'requests=%d failures=0 certificates=2 after_renewal=20' "$attempt"; return
    fi
    sleep .5
  done
  return 1
}
refuse_duplicate() {
  local second=$scratch/second.json other service id result=0
  other=$(api --output json project --organisation "$org" create second-hostname | jq -er .id) || return
  (
    project=$other
    grant_ingress && apply "$app" >/dev/null && service=$(cli service show web | jq -er .id) || exit 1
    route_spec "$service" free second-acceptance.example.com >"$second" || exit 1
    id=$(cat /proc/sys/kernel/random/uuid) || exit 1
    ingress_write cli permanent route create "$id" --spec "$second" >/dev/null || exit 1
    ingress_write hostname_cli claim "$id" --generation 1 --node "$host_node" |
      jq -e '.state == "pending" and .generation >= 1' >/dev/null || exit 1
    route_spec "$service" second >"$second" || exit 1
    id=$(cat /proc/sys/kernel/random/uuid) || exit 1
    ingress_write cli permanent route create "$id" --spec "$second" >/dev/null || exit 1
    ingress_write hostname_cli claim "$id" --generation 1 --node "$host_node" >"$scratch/duplicate-claim" 2>"$scratch/duplicate-error" || result=$?
    local problem
    problem=$(error_code <"$scratch/duplicate-error") || exit 1
    printf 'cli_exit=%d problem=%s\n' "$result" "$problem"
    [[ $result == 5 && $problem == hostname_unavailable ]] || exit 1
  ) || return
  printf 'projects=2 uncontested_claims=2 conflicting_claims_refused=1'
}
withdraw() {
  ingress_write hostname_cli withdraw "$route" --generation "$generation" >/dev/null || return
  local attempt
  for ((attempt = 0; attempt < 45; attempt++)); do
    if hostname_cli status "$route" | jq -e '.state == "released" and .readyNodes == []' >/dev/null; then
      if "$CVL_SSH" "$host_address" true </dev/null; then
        if ! LC_ALL=C timeout 4 bash -c 'exec 9<>"/dev/tcp/$1/443"' bash "$host_address" 2>"$scratch/withdraw.err" &&
          grep -Fq 'Connection refused' "$scratch/withdraw.err"; then
          printf 'published_endpoints=0'
          return
        fi
      fi
    fi
    sleep 2
  done
  return 1
}
verified() {
  hostname_cli verify "$route" --generation "$generation" >"$scratch/verification" &&
    { jq -c "{state,result:.verification.result}" "$scratch/verification" >&2 || true; } &&
    jq -e '(.state == "verified" or .state == "active") and .verification.result == "matched"' "$scratch/verification" >/dev/null
}
page_secure() { [[ $(https_answer) == acceptance ]]; }
scenario() {
  step='configure the local authority and resolver on the control nodes'
  setup_authority
  local service txt
  read -r host_address host_node < <(awk 'NR == 4 {print $1, $2}' "$CVL_TEST_TMP/nodes.tsv")
  step='grant ingress and publish the web route'
  ingress_write api --output json ingress operator set-addresses "$host_node" --address "$host_address" >/dev/null
  ingress_write api --output json ingress operator set-shared-web-listeners "$host_node" --address "$host_address" --port 80 --port 443 >/dev/null
  grant_ingress
  jq -cn --arg image "$CVL_IMAGE" --arg script "$app_start" '{stack:"tls",services:{web:{architecture:"x86_64",replicas:2,
    containers:{web:{image:$image,memory:"32MiB",command:["/bin/sh","-ec"],args:[$script],ports:{http:8080}}}}}}' >"$app"
  apply "$app" >/dev/null
  service=$(cli service show web | jq -er .id)
  route_spec "$service" site >"$scratch/route"
  route=$(cat /proc/sys/kernel/random/uuid)
  ingress_write cli permanent route create "$route" --spec "$scratch/route" >/dev/null
  generation=$(ingress_write hostname_cli claim "$route" --generation 1 --node "$host_node" | jq -er .generation)
  txt=$(hostname_cli txt "$route" | jq -ce --arg address "$host_address" '{(.name):{TXT:[.value]},"acceptance.example.com":{A:[$address]}}')
  outside_dns "$txt"
  step='verify the TXT record'
  wait_for 75 verified
  check 'forced renewal without interruption' renewal || true
  check 'hostname claim by another project refused' refuse_duplicate || true
  if page_secure; then
    check 'withdrawal closes address' withdraw || true
  else
    skip_check 'withdrawal closes address' 'the verified hostname did not serve HTTPS before withdrawal'
  fi
}
