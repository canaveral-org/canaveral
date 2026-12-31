#!/usr/bin/env bash
# Controls the QEMU children of this run, using the runner's private directory.
set -euo pipefail
: "${CVL_TEST_TMP:?}"
slot=$2
[[ $slot =~ ^[1-6]$ && $CVL_TEST_TMP == "$RUNNER_TEMP"/cvl-acceptance.* ]] || exit 2
guest=$CVL_TEST_TMP/n$slot
case $1 in
  off)
    pid=$(cat "$guest/qemu.pid")
    [[ $(ps -p "$pid" -o comm=) == *qemu-system-x86* ]] || exit 2
    kill -KILL "$pid"
    ;;
  on)
    [[ -f $guest/root.qcow2 && -f $guest/seed.img ]] || exit 2
    if [[ -f $guest/qemu.pid ]] && kill -0 "$(cat "$guest/qemu.pid")" 2>/dev/null; then exit 2; fi
    memory=3072
    cpus=${CVL_HOST_CPUS:?}
    if ((slot <= 3)); then
      memory=1400
      cpus=1
    fi
    printf -v mac '52:54:00:57:00:%02x' "$slot"
    qemu-system-x86_64 -enable-kvm -cpu host -smp "$cpus" -m "$memory" -display none -monitor none -serial "file:$guest/serial.log" \
      -drive "file=$guest/root.qcow2,if=virtio,format=qcow2,discard=unmap,cache=writeback" \
      -drive "file=$guest/seed.img,if=virtio,format=raw,readonly=on" \
      -netdev "tap,id=nic,ifname=cvlacc$slot,script=no,downscript=no" -device "virtio-net-pci,netdev=nic,mac=$mac" \
      >"$guest/qemu.log" 2>&1 &
    printf '%d\n' "$!" >"$guest/qemu.pid"
    ;;
  *) exit 2 ;;
esac
