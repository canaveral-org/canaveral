#!/usr/bin/env bash
# FD 4 is the Actions command stream, separate from the captured fixture logs.
set -euo pipefail
while IFS= read -r line || [[ -n $line ]]; do
  [[ -n $line && $line != -----* ]] || continue
  line=${line//%/%25}
  line=${line//$'\r'/%0D}
  printf '::add-mask::%s\n' "$line" >&4
done
