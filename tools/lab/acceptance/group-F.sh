#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh.
hostname_cli() { api --output json ingress project --organisation "$org" --project "$project" hostname "$@"; }
grant_ingress() {
  local member
  member=$(cli member list | jq -er '.items[0].id') || return
  api --output json ingress project --organisation "$org" --project "$project" grant "$member" >/dev/null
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
      printf "172.30.57.1 authority.example.com\n" >>/etc/hosts
      ln -sf /etc/canaveral-core/acceptance-resolv.conf /etc/resolv.conf
      printf "nameserver 172.30.57.1\n" >/etc/canaveral-core/acceptance-resolv.conf
      systemctl restart canaveral-core.service
    ' <"$wrapping" || return
  done
  rm -f "$wrapping"
}
route_spec() {
  jq -cn --arg service "$1" --arg name "$2" '{schemaVersion:1,name:$name,workload:{kind:"route",
    config:{listener:{kind:"https",hostname:"acceptance.example.com"},backend:{kind:"service",serviceId:$service,port:"http"},audience:"public"}}}'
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
  local first current attempt
  first=$(serial) || return
  for ((attempt=1; attempt<=330; attempt++)); do
    [[ $(https_answer) == acceptance ]] || { printf 'requests=%d failures=1' "$attempt"; return 1; }
    current=$(serial) || return
    if [[ $current != "$first" ]]; then printf 'requests=%d failures=0 certificates=2' "$attempt"; return; fi
    sleep .5
  done
  return 1
}
refuse_duplicate() {
  local second=$scratch/second.json other previous=$project id result=0
  other=$(api --output json project --organisation "$org" create second-hostname | jq -er .id) || return
  ( project=$other
    grant_ingress && apply "$app" >/dev/null && id=$(cli service show web | jq -er .id) || exit 1
    route_spec "$id" second >"$second"
    id=$(cat /proc/sys/kernel/random/uuid)
    cli route create "$id" --spec "$second" >/dev/null || exit 1
    hostname_cli claim "$id" --generation 1 --node "$host_node" >"$scratch/duplicate-claim" 2>"$scratch/duplicate-error" || result=$?
    [[ $result == 5 ]] || exit 1
  ) || return
  project=$previous
  printf 'projects=2 conflicting_claims_refused=1'
}
withdraw() {
  hostname_cli withdraw "$route" --generation "$generation" >/dev/null || return
  local attempt
  for ((attempt=0;attempt<45;attempt++)); do
    if hostname_cli status "$route" | jq -e '.state == "released" and .readyNodes == []' >/dev/null; then
      if ! timeout 4 bash -c 'exec 9<>"/dev/tcp/$1/443"' bash "$host_address"; then
        printf 'published_endpoints=0'
        return
      fi
    fi
    sleep 2
  done
  return 1
}
verified() {
  hostname_cli verify "$route" --generation "$generation" >"$scratch/verification" &&
    jq -e '.state != "pending"' "$scratch/verification" >/dev/null
}
page_secure() { [[ $(https_answer) == acceptance ]]; }
scenario() {
  setup_authority
  local service txt
  read -r host_address host_node < <(awk 'NR == 4 {print $1, $2}' "$CVL_TEST_TMP/nodes.tsv")
  api --output json ingress operator set-shared-web-listeners "$host_node" --address "$host_address" --port 80 --port 443 >/dev/null
  grant_ingress
  jq -cn --arg image "$CVL_IMAGE" --arg script "$app_start" '{stack:"tls",services:{web:{architecture:"x86_64",replicas:2,
    containers:{web:{image:$image,memory:"32MiB",command:["/bin/sh","-ec"],args:[$script],ports:{http:8080}}}}}}' >"$app"
  apply "$app" >/dev/null
  service=$(cli service show web | jq -er .id)
  route_spec "$service" site >"$scratch/route"
  route=$(cat /proc/sys/kernel/random/uuid)
  cli route create "$route" --spec "$scratch/route" >/dev/null
  generation=$(hostname_cli claim "$route" --generation 1 --node "$host_node" | jq -er .generation)
  txt=$(hostname_cli txt "$route" | jq -ce --arg address "$host_address" '{(.name):{TXT:[.value]},"acceptance.example.com":{A:[$address]}}')
  outside_dns "$txt"
  wait_for 50 verified
  wait_for 100 page_secure
  check 'forced renewal without interruption' renewal || true
  check 'hostname claim by another project refused' refuse_duplicate || true
  check 'withdrawal closes address' withdraw || true
}
