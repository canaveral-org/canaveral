#!/usr/bin/env bash
set -euo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
root=$(cd "$here/../../.." && pwd -P)
lab=$root/tools/lab/lab

usage() {
  echo 'Usage: tools/lab/acceptance/run.sh [--inventory] {all|A|B|C|D|E|F|G|H} [REF]'
  echo 'Runs the three-node installer preflight. REF defaults to origin/main.'
}
if [[ ${1:-} == --help ]]; then usage; exit 0; fi
if [[ ${1:-} == --inventory ]]; then
  [[ $# == 2 ]] || { usage >&2; exit 2; }
  exec node "$here/results.mjs" "$2"
fi
[[ $# -ge 1 && $# -le 2 ]] || { usage >&2; exit 2; }
selection=$1
case "$selection" in all|A|B|C|D|E|F|G|H) ;; *) usage >&2; exit 2 ;; esac
commit=$(git -C "$root" rev-parse --verify --end-of-options "${2:-origin/main}^{commit}")
blocked() {
  node "$here/results.mjs" "$selection" "$1"
  exit 1
}
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || blocked 'the Lima lab requires Apple silicon macOS'
mem=$(memory_pressure -Q) || blocked 'could not measure host memory'
free_percent=$(awk '/System-wide memory free percentage/ {gsub(/%/, "", $NF); print $NF}' <<<"$mem")
[[ $free_percent =~ ^([1-9]?[0-9]|100)$ ]] || blocked 'could not read host free memory'
memory_bytes=$(sysctl -n hw.memsize) || blocked 'could not read host RAM size'
free_kib=$(df -Pk /private/tmp | awk 'NR == 2 {print $4}')
[[ $memory_bytes =~ ^[0-9]+$ && $free_kib =~ ^[0-9]+$ ]] || blocked 'could not measure lab capacity'
gib=$((1024 ** 3))
free_bytes=$((memory_bytes * free_percent / 100))
printf '{"preflight":"capacity","commit":"%s","freeMemoryBytes":%s,"freeDiskKiB":%s,"guestMemoryGiB":12,"guestDiskGiB":48}\n' \
  "$commit" "$free_bytes" "$free_kib"
((free_bytes >= 16 * gib)) || blocked 'three guests must leave at least 4 GiB free memory'
((free_kib >= 52 * 1024 * 1024)) || blocked 'three guest disks must leave at least 4 GiB free disk space'

scratch=$(mktemp -d /private/tmp/cvl-three-node.XXXXXXXX)
export CANAVERAL_LAB_HOME=$scratch/lima CANAVERAL_LAB_PROFILE=cluster
attempted=()
# shellcheck disable=SC2329 # Invoked by the EXIT trap.
cleanup() {
  local status=$? guest
  local leftovers=false
  trap - EXIT
  for guest in ${attempted[@]+"${attempted[@]}"}; do
    if [[ -d $CANAVERAL_LAB_HOME/$guest ]]; then
      "$lab" stop "$guest" >"$scratch/stop.log" 2>&1 || true
      "$lab" destroy "$guest" >"$scratch/destroy.log" 2>&1 || "$lab" clean "$guest" >"$scratch/clean.log" 2>&1 || leftovers=true
    elif [[ -f $CANAVERAL_LAB_HOME/.canaveral-lab-pending/$guest ]]; then
      # An interrupted create can have its journal without an instance.
      "$lab" clean "$guest" >"$scratch/clean.log" 2>&1 || leftovers=true
    fi
  done
  if $leftovers; then
    printf 'Guest cleanup requires attention in %s\n' "$scratch" >&2
    exit 1
  fi
  rm -rf -- "$scratch"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
for slot in 1 2 3; do
  guest=cvl-lab-acc$slot
  attempted+=("$guest")
  if ! "$lab" create "$guest" --no-nested >"$scratch/create.log" 2>&1; then
    if grep -Fq 'must leave four logical CPUs for the host' "$scratch/create.log"; then
      blocked 'the Lima lab capacity guard requires four logical CPUs free after accounting for active VMs'
    fi
    blocked "the Lima lab could not create $guest"
  fi
done
"$lab" sync cvl-lab-acc1 "$root" "$commit" >"$scratch/sync.log" 2>&1 || blocked 'could not sync the pinned commit'
binary=/opt/canaveral-lab/target/release/canaverald
"$lab" run cvl-lab-acc1 -- cargo build --locked --release -p canaverald \
  >"$scratch/build.log" 2>&1 || blocked 'the Linux release build failed'
"$lab" run cvl-lab-acc1 -- cat "$binary" >"$scratch/canaverald" 2>"$scratch/copy.log" || blocked 'could not read the pinned installer'
digest=$(shasum -a 256 "$scratch/canaverald" | awk '{print $1}')
for slot in 2 3; do
  "$lab" run "cvl-lab-acc$slot" -- bash -euc '
    cat > "$1"
    printf "%s  %s\n" "$2" "$1" | sha256sum --check --quiet
    chmod 0755 "$1"
  ' bash "$binary" "$digest" <"$scratch/canaverald" >"$scratch/copy.log" 2>&1 || blocked 'could not stage a verified installer on each guest'
done
refused=0
failed=0
for slot in 1 2 3; do
  mode=control-join
  if [[ $slot == 1 ]]; then mode=bootstrap; fi
  status=0
  "$lab" run "cvl-lab-acc$slot" --root -- bash -s -- "$mode" "$slot" \
    <"$here/installer-probe.sh" >"$scratch/install.log" 2>&1 || status=$?
  case "$status" in
    0) result=pass ;;
    42) result=fail; refused=$((refused + 1)) ;;
    *) result=fail; failed=$((failed + 1)) ;;
  esac
  printf '{"preflight":"control installer with container runtime","slot":%d,"mode":"%s","status":"%s","exit":%d}\n' \
    "$slot" "$mode" "$result" "$status"
done
if ((refused > 0)); then blocked 'installer refused the container runtime in a replicated control installation'; fi
if ((failed > 0)); then blocked 'at least one guest failed the control installer preflight'; fi
blocked 'live A–H scenarios are unimplemented after the installer preflight'
