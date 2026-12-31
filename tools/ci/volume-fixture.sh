#!/usr/bin/env bash
# Run the snapshot tests on real filesystems, each in a loop-mounted image.
# Only for a disposable Linux guest: it needs root through sudo, loop devices
# and the ext4, XFS and Btrfs tools.
set -euo pipefail

for tool in mkfs.xfs mkfs.btrfs jq; do
  PATH="$PATH:/usr/sbin" command -v "$tool" >/dev/null || {
    echo "install $tool first (xfsprogs, btrfs-progs, jq)" >&2
    exit 1
  }
done
test_bin=$(cargo test -p canaveral-volume --test snapshot_native --locked --no-run --message-format=json-render-diagnostics |
  jq -r 'select(.profile.test == true and .target.name == "snapshot_native") | .executable')
fixture=$(sudo -n mktemp -d /run/cnv-volume.XXXXXX)
images=$(mktemp -d "$HOME/cnv-volume.XXXXXX")
devices=()
cleanup() {
  local device
  for mount in ext4 xfs btrfs small promised traced busy sectors stable; do
    if mountpoint -q "${fixture:?}/${mount:?}"; then
      sudo -n umount "${fixture:?}/${mount:?}"
    fi
    if test -d "${fixture:?}/${mount:?}"; then
      sudo -n rmdir "${fixture:?}/${mount:?}"
    fi
    rm -f -- "${images:?}/${mount:?}"
  done
  # One whose mount failed. The others left with their mount.
  for device in "${devices[@]}"; do
    if sudo -n losetup --noheadings --output BACK-FILE "$device" 2>/dev/null | grep -F "${images:?}/" >/dev/null; then
      sudo -n losetup --detach "$device"
    fi
  done
  sudo -n rmdir "${fixture:?}"
  rmdir "${images:?}"
}
trap cleanup EXIT
sudo -n chmod 755 "$fixture"

image() {
  local name=$1 size=$2
  shift 2
  truncate -s "$size" "$images/$name"
  sudo -n "$@" "$images/$name" >/dev/null
  sudo -n mkdir "$fixture/$name"
  sudo -n mount -o loop "$images/$name" "$fixture/$name"
}
# An image on a disk of its own, for what `mount -o loop` cannot set.
disk() {
  local name=$1 device
  shift
  truncate -s 112M "$images/$name"
  device=$(sudo -n losetup --find --show "$@" "$images/$name")
  devices+=("$device")
  sudo -n mkfs.ext4 -q "$device"
  sudo -n mkdir "$fixture/$name"
  test "$name" != stable || echo 1 | sudo -n tee "/sys/block/${device#/dev/}/queue/stable_writes" >/dev/null
  sudo -n mount "$device" "$fixture/$name"
  # The mount keeps the device until it ends.
  sudo -n losetup --detach "$device"
}
image ext4 512M mkfs.ext4 -q
image xfs 512M mkfs.xfs -q -m reflink=1
image btrfs 512M mkfs.btrfs -q
image small 112M mkfs.ext4 -q -m 0
image promised 112M mkfs.ext4 -q -m 0
image traced 128M mkfs.ext4 -q
image busy 768M mkfs.ext4 -q -m 0
disk sectors --sector-size 4096
disk stable

# Volume mounts of the tests stay in a mount namespace of their own.
sudo -n env CNV_VOLUME_FIXTURE="$fixture" unshare --mount --propagation private \
  "$test_bin" --ignored --nocapture --test-threads 1
