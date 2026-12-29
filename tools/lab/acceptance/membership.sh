#!/usr/bin/env bash
# shellcheck disable=SC2329 # Sourced by the cluster and promotion rehearsals.
control_set() { operator_cli node control-set; }
revision() { jq -ce '.current | {term,index,leader}'; }
member_request() { request --operation-id "$1" node membership <<<"$2"; }
membership() {
  local change=$1 operation rev control prepare action applied checkpoint _pass
  operation=$(cat /proc/sys/kernel/random/uuid) || return
  control=$(retry 60 control_set </dev/null) || return
  rev=$(revision <<<"$control") || return
  prepare=$(jq -cn --argjson rev "$rev" --argjson change "$change" '{action:"prepare",expectedRevision:$rev,change:$change}') || return
  retry 45 member_request "$operation" "$prepare" >/dev/null || return
  for _pass in {1..120}; do
    if control=$(control_set); then
      jq -e --arg operation "$operation" '.pending == null or .pending.operationId == $operation' <<<"$control" >/dev/null || {
        printf 'another control membership change is pending\n' >&2
        return 1
      }
      checkpoint=$(jq -c '.pending.checkpointRequired // empty' <<<"$control") || return
      if [[ -n $checkpoint ]]; then
        action=$(jq -cn --argjson position "$checkpoint" '{action:"archive",position:$position}') || return
        member_request "$operation" "$action" >/dev/null || true
      else
        rev=$(jq -c --argjson rev "$rev" '.pending.jointRevision // $rev' <<<"$control") || return
        action=$(jq -cn --argjson rev "$rev" '{action:"apply", expectedRevision:$rev}') || return
        if applied=$(member_request "$operation" "$action") && jq -e '.position and .withdrawn != true' <<<"$applied" >/dev/null; then
          return
        fi
      fi
    fi
    sleep 2
  done
  return 1
}
