#!/usr/bin/env bash
# shellcheck disable=SC2154,SC2329 # Sourced by groups.sh, which provides scratch.
control_report() {
  local report now started
  report=$("$CVL_SSH" "$1" sudo -n bash -euc '
    service=canaveral-core.service
    started=0
    if systemctl is-active --quiet "$service"; then
      stamp=$(systemctl show --property=ExecMainStartTimestamp --value "$service")
      started=$(date --date "$stamp" +%s)
    fi
    printf "%s %s\n" "$(date +%s)" "$started"
    cat /run/canaveral-core/status.json
  ' </dev/null) || return
  read -r now started <<<"${report%%$'\n'*}"
  jq -c --argjson now "$now" --argjson started "$started" '
    .raftLeader as $leader |
    {
      nodeId: ($leader.nodeId | if type == "string" and test("^[0-9a-f-]{36}$") then . else null end),
      term: ($leader.term | if type == "number" and . > 0 then . else null end),
      status: (if $started == 0 then "inactive"
        elif (.reportedAt | type) != "number" or .reportedAt <= $started or
          .reportedAt > $now or $now - .reportedAt >= 10 then "stale"
        elif $leader.status == "known" then "known" else "unknown" end)
    }' <<<"${report#*$'\n'}"
}
settled_control_term() {
  local address index=0 term expected=
  for address in $CVL_NODES; do
    term=$(control_report "$address" |
      jq -cer 'select(.status == "known" and .nodeId != null and .term != null) | [.nodeId,.term]') || return 1
    if [[ -z $expected ]]; then
      expected=$term
    elif [[ $term != "$expected" ]]; then return 1; fi
    index=$((index + 1))
    ((index < 3)) || break
  done
  ((index == 3)) && printf '%s\n' "$expected"
}
settled_control() {
  local first second
  first=$(settled_control_term) || return
  sleep 2
  second=$(settled_control_term) && [[ $first == "$second" ]]
}
wait_for_control() {
  if wait_for "$1" settled_control; then return; fi
  local address index=0 report
  for address in $CVL_NODES; do
    report=$(control_report "$address" 2>/dev/null) ||
      report='{"nodeId":null,"term":null,"status":"unavailable"}'
    printf 'control %s leader: %s\n' "$address" "$report" >&2
    index=$((index + 1))
    ((index < 3)) || break
  done
  return 1
}
# Reads lines of "TIME ANSWERED" in milliseconds, and fails when the visitor was
# without an answer for ten seconds or one in five requests failed. The time
# before the first answer and after the last one counts too.
continuous_requests() { # FILE START END [strict]
  awk -v start="$2" -v up="$3" -v strict="${4:-}" 'BEGIN {last=start} $1 >= start && $1 <= up {
    samples++; if ($2 == 1) {if ($1-last > max) max=$1-last; last=$1} else failed++
  } END {if (up-last > max) max=up-last; printf "requests=%d failed=%d longest_gap_ms=%d",samples,failed,max
    exit !(samples && max < 10000 && (strict == "strict" ? !failed : failed*5 < samples))}' "$1"
}
# When control first gave a machine to SERVICE after SINCE, in milliseconds since
# 1970. The leader logs it; after a change of leader it can be another node.
first_reserved() { # SERVICE SINCE
  local address index=0 seen='' found
  for address in $CVL_NODES; do
    found=$("$CVL_SSH" "$address" sudo -n journalctl --unit canaveral-core.service --since "@$(($2 / 1000))" \
      --output cat --no-pager </dev/null) || return 1
    seen+=$(jq -Rr --arg id "$1" --argjson since "$2" 'fromjson? | objects |
      select(.fields.condition == "control_replacement_reserved" and .fields.service == $id) | .timestamp |
      capture("^(?<second>[^.]+)[.](?<part>[0-9]{3})[0-9]*Z$") |
      (.second + "Z" | fromdateiso8601) * 1000 + (.part | tonumber) | select(. >= $since)' <<<"$found")$'\n'
    index=$((index + 1))
    ((index < 3)) || break
  done
  ((index == 3)) && sort -n <<<"$seen" | awk 'NF {print; found=1; exit} END {exit !found}'
}
# Retry management reads while the API catches up after a control change.
retry_read() {
  local attempt result=1 error output
  error=$(mktemp "$scratch/management-read.XXXXXXXX") || return
  for ((attempt = 1; attempt <= 12; attempt++)); do
    if output=$("$@" 2>"$error"); then
      rm -f -- "$error"
      printf '%s\n' "$output"
      return
    else result=$?; fi
    if [[ $(error_code <"$error") != unavailable ]] &&
      ! grep -Eq '(^|[^0-9])503([^0-9]|$)|[Cc]onnection refused|[Ss]tore unavailable' "$error"; then
      break
    fi
    sleep 2
  done
  cat "$error" >&2
  rm -f -- "$error"
  return "$result"
}
