#!/usr/bin/env bash
# Builds the Console for a browser on a hosted runner, with everything it needs:
#   tools/release/console-web.sh <new directory>
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
output=${1:?Name a new directory}
tools=${RUNNER_TEMP:?Set a private scratch directory}/wasm-bindgen

cd "$root/src/apps/console"
"$root/tools/ci/retry.sh" rustup toolchain install
"$root/tools/ci/retry.sh" rustup target add wasm32-unknown-unknown
# It has to be the version that the Console links.
version=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
"$root/tools/ci/retry.sh" cargo install --locked --root "$tools" --version "$version" wasm-bindgen-cli
cd "$root"
PATH="$tools/bin:$PATH" node tools/release/console-web.mjs build --output "$output"
