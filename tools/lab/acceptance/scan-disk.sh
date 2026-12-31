#!/usr/bin/env bash
# Read the patterns on stdin. Report paths and categories without file contents.
set -euo pipefail
umask 077
scratch=$(mktemp -d /dev/shm/cvl-disk-scan.XXXXXXXX)
trap 'rm -rf -- "$scratch"' EXIT
cat >"$scratch/pattern"
[[ -s $scratch/pattern ]] || exit 2
export CVL_SCAN_PATTERN=$scratch/pattern

if (($# == 0)); then
  for required in /var/lib/canaveral-core /etc/canaveral-core /var/lib/.canaveral-core-install.json; do
    if [[ ! -e $required ]]; then
      printf 'read_error path=%q\n' "$required"; exit 2
    fi
  done
  set -- /var/lib/canaveral-core /etc/canaveral-core /var/lib/.canaveral-core-install.json
  if [[ -d /var/lib/canaveral-containers ]]; then set -- "$@" /var/lib/canaveral-containers; fi
fi

result=0
for root in "$@"; do
  if ! find "$root" -xdev -ignore_readdir_race -type f -print0 >"$scratch/files" 2>/dev/null; then
    printf 'read_error path=%q\n' "$root"
    result=2
  fi
  if ! xargs -0 -r -n 128 bash -c '
    emit() {
      local label=$1 path=$2 code=0
      grep -aFq -f "$CVL_SCAN_PATTERN" <<<"$path" || code=$?
      if [[ $code == 1 ]]; then printf "%s path=%q\n" "$label" "$path"
      else printf "%s path=[omitted]\n" "$label"; fi
    }

    scanned=0
    namespaces=0
    for path in "$@"; do
      code=0
      grep -aFq -f "$CVL_SCAN_PATTERN" -- "$path" 2>/dev/null || code=$?
      if ((code > 1)) && [[ ! -e $path && ! -L $path ]]; then
        # A disappearing file is retried once in case it was replaced.
        code=0
        grep -aFq -f "$CVL_SCAN_PATTERN" -- "$path" 2>/dev/null || code=$?
        if ((code > 1)) && [[ ! -e $path && ! -L $path ]]; then continue; fi
      fi
      case "$code" in
        0) scanned=$((scanned + 1)); emit match "$path" ;;
        1) scanned=$((scanned + 1)) ;;
        *)
          if [[ $(stat -f -c %T -- "$path" 2>/dev/null) == nsfs ]]; then
            namespaces=$((namespaces + 1))
          else
            emit read_error "$path"
          fi ;;

      esac
    done
    printf "counts %d %d\n" "$scanned" "$namespaces"
  ' bash <"$scratch/files" >>"$scratch/out"; then
    printf 'read_error path=%q\n' "$root"
    result=2
  fi
done
awk '
  $1 == "counts" { scanned += $2; namespaces += $3; next }
  { print }
  END { printf "files_scanned=%d nsfs_skipped=%d\n", scanned, namespaces }
' "$scratch/out"
if grep -q '^read_error ' "$scratch/out"; then
  result=2
elif grep -q '^match ' "$scratch/out" && ((result == 0)); then
  result=3
fi
exit "$result"
