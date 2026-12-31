#!/bin/bash
# Builds a small microVM image for this machine's architecture: the kernel, an
# Alpine root disk with the guest agent, and image.json with their digests.
# Run as root on Linux. AGENT is a static build of canaveral-agent, because
# Alpine has no glibc. Every download is checked against a pin before use.
set -euo pipefail
usage='usage: build.sh OUTPUT_DIRECTORY AGENT'
out=${1:?$usage}
agent=${2:?$usage}
[[ ! -e $out ]] || {
  echo 'Choose a new output directory' >&2; exit 1
}
[[ -f $agent && -x $agent ]] || {
  echo "Not an executable agent: $agent" >&2; exit 1
}
[[ $EUID == 0 ]] || {
  echo 'Requires root to keep file owners' >&2; exit 1
}
for tool in curl sha256sum tar mkfs.ext4 readelf; do
  command -v "$tool" >/dev/null || {
    echo "Missing build tool: $tool" >&2; exit 1
  }
done
if readelf -l "$agent" | grep INTERP >/dev/null; then
  echo 'The agent must be a static build' >&2; exit 1
fi

arch=$(uname -m)
alpine=3.25.1
case $arch in
  x86_64)
    kernel_sha=2e818477d7d6a7af007af7c3617c18da3ba23d146cfe08aee1c2ee604ec02aa7
    root_sha=b1382140c8e6c1b83d2aa7a1e2f1ea96d049110e9e75f79ea64af63ec0fa5a53
    ;;
  aarch64)
    kernel_sha=ca8c4e93815bc02680665030779fb5c99da46e90bc5bce90a7e9a4f759f3b509
    root_sha=ec3045bc27d4fdb0a6f4405f7f8a71058477832225c03f853f062e949d442964
    ;;
  *)
    echo "Unsupported architecture: $arch" >&2; exit 1
    ;;
esac

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
curl --fail --silent --show-error --location --retry 3 --retry-all-errors -o "$work/kernel" \
  "https://s3.amazonaws.com/spec.ccfc.min/firecracker-ci/20261202-5d68cf7f7993-0/$arch/vmlinux-6.18.62"
printf '%s  %s\n' "$kernel_sha" "$work/kernel" | sha256sum --check --quiet
curl --fail --silent --show-error --location --retry 3 --retry-all-errors -o "$work/root.tar.gz" \
  "https://dl-cdn.alpinelinux.org/alpine/v${alpine%.*}/releases/$arch/alpine-minirootfs-$alpine-$arch.tar.gz"
printf '%s  %s\n' "$root_sha" "$work/root.tar.gz" | sha256sum --check --quiet

mkdir "$work/root"
tar -xzf "$work/root.tar.gz" -C "$work/root" --numeric-owner
install -m 0755 "$agent" "$work/root/sbin/canaveral-agent"
install -d -m 0755 "$work/root/workspace"
# The disk lives for one boot, so it keeps no journal. The agent grows the file
# system to the size of the lease.
truncate -s 64M "$work/root.ext4"
SOURCE_DATE_EPOCH=1793491200 mkfs.ext4 -q -F -b 4096 -m 0 -O ^has_journal \
  -U 6f0f3a4e-6d0a-4a3e-9d5b-0a4c6f2a9b11 -E hash_seed=6f0f3a4e-6d0a-4a3e-9d5b-0a4c6f2a9b11 \
  -d "$work/root" "$work/root.ext4"

install -d -m 0755 "$out"
install -m 0444 "$work/kernel" "$work/root.ext4" "$out/"
digest() { sha256sum "$out/$1" | cut -d' ' -f1; }
printf '{"architecture":"%s","kernel":{"path":"kernel","sha256":"%s"},"disk":{"path":"root.ext4","sha256":"%s"}}\n' \
  "$arch" "$(digest kernel)" "$(digest root.ext4)" >"$out/image.json"
cat "$out/image.json"
