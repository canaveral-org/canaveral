#!/usr/bin/env bash
# Runs the microVM tests of the daemon on real KVM. Use a disposable Linux
# machine with /dev/kvm and sudo. It removes what it installs.
set -euo pipefail
case "${1:-}" in "" | --priority-only) ;; *) exit 2 ;; esac

[[ $(uname -s) == Linux ]] || {
  echo 'Requires Linux' >&2; exit 1
}
sudo -n test -c /dev/kvm || {
  echo 'Required /dev/kvm is absent' >&2; exit 1
}
[[ $(stat -fc %T /sys/fs/cgroup) == cgroup2fs ]] || {
  echo 'Requires cgroup v2' >&2; exit 1
}
arch=$(uname -m)
work=$(mktemp -d)
fixture=$(sudo -n mktemp -d /var/lib/canaveral-microvm-fixture.XXXXXXXX)
trap 'rm -rf -- "$work"; sudo -n rm -rf -- "$fixture"' EXIT
sudo -n chmod 0755 "$fixture"

# shellcheck disable=SC2016 # The JavaScript template uses its own interpolation.
read -r url digest < <(node -e '
  const source = require("node:fs").readFileSync("src/core/compute/backends/vm/providers/kvm/firecracker.rs", "utf8");
  const pin = source.match(new RegExp(`"(https://[^"]+-${process.argv[1]}\\.tgz)",\\s*"([0-9a-f]{64})"`));
  if (!pin) process.exit(1);
  console.log(pin[1], pin[2]);
' "$arch")
curl --fail --silent --show-error --location --retry 3 --retry-all-errors -o "$work/engine.tgz" "$url"
printf '%s  %s\n' "$digest" "$work/engine.tgz" | sha256sum --check --quiet
sudo -n install -m 0444 "$work/engine.tgz" "$fixture/engine.tgz"

tools/ci/retry.sh rustup target add "$arch-unknown-linux-musl"
RUSTFLAGS='-C target-feature=+crt-static -C relocation-model=static' \
  cargo build --locked --release --target "$arch-unknown-linux-musl" -p canaveral-agent --bin canaveral-agent
target=${CARGO_TARGET_DIR:-target}
sudo -n bash tools/build/microvm-image/build.sh "$fixture/image" \
  "$target/$arch-unknown-linux-musl/release/canaveral-agent"

# The worker test drives control with the client program.
cargo build -p canaveral-cli --locked
test_binary() {
  # Through a file: Node can crash while it reads a pipe that Cargo still writes to.
  cargo test -p canaverald --test "$1" --locked --no-run --message-format=json 2>/dev/null >"$work/messages.json"
  node -e '
    const lines = require("node:fs").readFileSync(process.argv[2], "utf8").trim().split("\n").map(line => JSON.parse(line));
    const target = lines.find(line => line.reason === "compiler-artifact" &&
      line.target.name === process.argv[1] && line.executable);
    if (!target) process.exit(1);
    console.log(target.executable);
  ' "$1" "$work/messages.json"
}
run() { sudo -n env "CNV_MICROVM_FIXTURE=$fixture" "$@" --ignored --nocapture --test-threads=1; }
worker=$(test_binary durable)
if [[ ${1:-} == --priority-only ]]; then
  run "$worker" microvm_host::priority_trial_on_runner_pauses_and_reboots_the_same_lease
else
  runner=$(test_binary microvm_native)
  run "$runner"
  run "$worker" microvm_host::
fi
