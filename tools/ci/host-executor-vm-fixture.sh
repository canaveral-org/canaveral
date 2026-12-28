#!/usr/bin/env bash
# A real Ubuntu guest in the real executor: its disk, its network and its way
# back. Needs KVM, QEMU and UEFI firmware, and root for the network.
source tools/ci/container-fixture.sh

test -e /dev/kvm || { echo "This host has no KVM" >&2; exit 1; }
case $(uname -m) in
  aarch64) code=/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd variables=/usr/share/AAVMF/AAVMF_VARS.fd ;;
  x86_64) code=/usr/share/OVMF/OVMF_CODE_4M.fd variables=/usr/share/OVMF/OVMF_VARS_4M.fd ;;
esac
# Kept between runs where the caller gives a folder: the image is large.
images=${CNV_VM_IMAGES:-$fixture/system-images}
sudo install -d -m 0700 -- "$images"

cc -std=c17 -O2 -Wall -Wextra -Werror -static -o "$downloads/host-http" \
  src/core/compute/backends/container/tests/fixtures/host_http.c
sudo install -m 0755 -- "$downloads/host-http" "$fixture/host-http"

cargo build -p canaveral-vm --features testing --example qemu-helper --locked
helper=$(realpath -- "${CARGO_TARGET_DIR:-target}/debug/examples/qemu-helper")
# Through a file: Node can crash while it reads a pipe that Cargo still writes to.
cargo test -p canaverald --features native-host-fixture --bin canaverald --locked --no-run --message-format=json-render-diagnostics > "$downloads/messages.json"
test_bin=$(
  node -e '
    const messages = require("node:fs").readFileSync(process.argv[1], "utf8").trim().split("\n").map(line => JSON.parse(line));
    const target = messages.find(message => message.reason === "compiler-artifact" &&
      message.target.name === "canaverald" && message.target.kind.includes("bin") &&
      message.profile.test && message.executable);
    if (!target) process.exit(1);
    console.log(target.executable);
  ' "$downloads/messages.json"
)

sudo install -d -m 0700 -- "$fixture/service-mounts"
sudo mount --bind "$fixture/service-mounts" "$fixture/service-mounts"
sudo mount --make-private "$fixture/service-mounts"
settings=(
  "CNV_CONTAINER_FIXTURE=$CNV_CONTAINER_FIXTURE"
  "CNV_VM_IMAGES=$images"
  "CNV_QEMU_SYSTEM=/usr/bin/qemu-system-$(uname -m)"
  "CNV_QEMU_FIRMWARE_CODE=$(realpath -- "$code")"
  "CNV_QEMU_FIRMWARE_VARS=$(realpath -- "$variables")"
  "CNV_QEMU_HELPER=$helper"
  # The whole case runs on one thread, whose usual 2 MiB is too little for it
  # without optimisation.
  "RUST_MIN_STACK=$((16 << 20))"
)
cases=node_enrolment::control::renewal_tests::host_executor_native
# The case itself has no way out, so the image is fetched before it.
sudo -n env "${settings[@]}" "$test_bin" --exact "$cases::machine::the_system_image_is_on_this_host" --ignored --nocapture
namespace=org-00000000000000000000000000000005
sudo -n env "${settings[@]}" unshare --net -- sh -ec '
  ip link set lo up
  sysctl -qw net.ipv4.ip_forward=1 net.ipv4.conf.default.rp_filter=0 net.ipv4.conf.all.rp_filter=0
  if test -f /proc/sys/net/bridge/bridge-nf-call-iptables; then
    sysctl -qw net.bridge.bridge-nf-call-iptables=0
  fi
  exec "$1" --exact "$2" --ignored --nocapture
' fixture "$test_bin" "$cases::enrolled_vm_keeps_its_disk_and_reaches_its_project" || {
  # A test that crashed leaves its executor behind, which holds the output open.
  sudo -n sh -c '
    for process in /proc/[0-9]*; do
      test "$(readlink "$process/exe")" != "$1" || kill -KILL "${process#/proc/}"
    done
  ' leftovers "$test_bin" || true
  exit 1
}
check_container_fixture_cleanup
