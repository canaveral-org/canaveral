#!/usr/bin/env bash
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_OS:-} == Linux && ${ImageOS:-} == ubuntu24 ]]
: "${RUNNER_TEMP:?}" "${CARGO_TARGET_DIR:?}"
packages=$RUNNER_TEMP/cvl-console-packages
mkdir -p "$packages"
node tools/release/console-deb.mjs build --output "$packages/current"

if [[ ${BUILD_PREVIOUS:-false} == true ]]; then
  # The actual preceding Console code on main, before the frame trial.
  previous=910943187b13db732da5e4b0d72873e3fdddd228
  # Keeping the hosted checkout path stable also keeps the compiler's
  # path-remapping flags stable, so dependencies can be reused.
  original=$(git symbolic-ref --quiet --short HEAD || git rev-parse HEAD)
  git switch --quiet --detach "$previous"
  trap 'git switch --quiet "$original"' EXIT
  node tools/release/console-deb.mjs build --output "$packages/previous"
fi
