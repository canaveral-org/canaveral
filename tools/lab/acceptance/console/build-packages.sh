#!/usr/bin/env bash
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_OS:-} == Linux && ${ImageOS:-} == ubuntu24 ]]
: "${RUNNER_TEMP:?}" "${CARGO_TARGET_DIR:?}"
packages=$RUNNER_TEMP/cvl-console-packages
mkdir -p "$packages"
if [[ ${BUILD_CURRENT:-true} == true ]]; then
  node tools/release/console-deb.mjs build --output "$packages/current"
fi

build_at() {
  # Keeping the hosted checkout path stable also keeps the compiler's
  # path-remapping flags stable, so dependencies can be reused.
  git switch --quiet --detach "$1"
  (cd src/apps/console && rustup toolchain install)
  node tools/release/console-deb.mjs build --output "$2"
}
original=$(git symbolic-ref --quiet --short HEAD || git rev-parse HEAD)
trap 'git switch --quiet "$original"' EXIT
if [[ ${BUILD_CURRENT:-true} == true && ${BUILD_PREVIOUS:-false} == true ]]; then
  build_at "${TRIAL_PREVIOUS_REVISION:?}" "$packages/previous"
fi
if [[ ${BUILD_COMPAT:-false} == true ]]; then
  build_at "${TRIAL_COMPAT_REVISION:?}" "$RUNNER_TEMP/cvl-console-compat"
fi
