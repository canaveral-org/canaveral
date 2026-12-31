#!/usr/bin/env bash
# Only a fingerprint leaves the control node, and only before replacement.
set -euo pipefail
mode=$1
key=$2

fingerprint() {
  local digest
  [[ -f $1 && ! -L $1 ]] || return 1
  digest=$(sha256sum <"$1") || return
  printf '%s\n' "${digest%% *}"
}

case "$mode" in
  current)
    if [[ -e $key || -L $key ]]; then
      fingerprint "$key"
    else
      fingerprint "$key.offered"
    fi
    ;;
  retired)
    IFS= read -r previous
    [[ $previous =~ ^[0-9a-f]{64}$ ]]
    # Every file beside the key counts: the daemon names an offered, candidate or
    # numbered copy after it, and writes each through a temporary file.
    shopt -s nullglob dotglob
    fingerprint "$key" >/dev/null
    for path in "${key%/*}"/*; do
      if [[ $path == "$key"* ]]; then
        observed=$(fingerprint "$path")
      else
        [[ -f $path && ! -L $path ]] || continue
        # A temporary file may disappear while it is read.
        observed=$(fingerprint "$path") || {
          [[ -e $path ]] && exit 1; continue
        }
      fi
      if [[ $observed == "$previous" ]]; then
        printf 'retired secrets key is still present\n' >&2
        exit 1
      fi
    done
    ;;
  *) exit 2 ;;
esac
