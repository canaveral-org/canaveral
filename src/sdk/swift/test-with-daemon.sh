#!/bin/bash
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
work="$root/target/apple-trial"
mkdir -p "$work"
export CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked -j 5 -p canaverald --no-default-features
cargo build --locked -j 5 -p canaveral-mobile-bridge --example apple_fixture
fixture=$(mktemp -d "$work/fixture.XXXXXX")
mkfifo "$fixture/stop"
exec 3<>"$fixture/stop"
CANAVERAL_CONSOLE_TEST_DAEMON="$root/target/debug/canaverald" \
    "$root/target/debug/examples/apple_fixture" <&3 >"$fixture/ready" 2>"$fixture/error" &
pid=$!
cleanup() {
    if kill -0 "$pid" 2>/dev/null; then printf '\n' >&3; fi
    wait "$pid" || cat "$fixture/error" >&2
    exec 3>&-
    rm -rf "$fixture"
}
trap cleanup EXIT
for ((i = 0; i < 300; i++)); do
    [[ -s "$fixture/ready" ]] && break
    kill -0 "$pid" 2>/dev/null || exit 1
    sleep 0.1
done
read -r -a values <"$fixture/ready"
names=(ADDRESS ACCOUNT ORGANISATION PROJECT SERVICE TLS_ORIGIN TLS_LINK)
for i in "${!names[@]}"; do
    name="CANAVERAL_TEST_${names[i]}"
    export "$name=${values[i]:-}" "TEST_RUNNER_$name=${values[i]:-}"
done
if [[ -n "${CANAVERAL_TEST_PUBLIC_TLS:-}" ]]; then
    export TEST_RUNNER_CANAVERAL_TEST_PUBLIC_TLS="$CANAVERAL_TEST_PUBLIC_TLS"
fi
"$@"
