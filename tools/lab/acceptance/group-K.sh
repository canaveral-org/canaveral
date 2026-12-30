#!/usr/bin/env bash
# shellcheck disable=SC2034,SC2154,SC2329 # Sourced by groups.sh on the hosted runner.
scenario() {
  local address host arch image_status=0 state=/var/lib/canaveral-core bundle=/opt/cvl-acceptance/priority
  read -r address host < <(sed -n '4p' "$CVL_TEST_TMP/nodes.tsv")
  [[ -n $host && $address =~ ^172\.30\.57\.14$ ]]
  arch=$(uname -m)
  step='build and transfer the pinned sandbox image'
  tools/ci/retry.sh rustup target add "$arch-unknown-linux-musl"
  RUSTFLAGS='-C target-feature=+crt-static -C relocation-model=static' \
    cargo build --locked --release --target "$arch-unknown-linux-musl" -p canaveral-agent --bin canaveral-agent
  sudo -n bash tools/build/microvm-image/build.sh "$scratch/image" \
    "${CARGO_TARGET_DIR:-target}/$arch-unknown-linux-musl/release/canaveral-agent" >/dev/null || image_status=$?
  if [[ -d $scratch/image ]]; then
    sudo -n chown "$(id -u):$(id -g)" "$scratch/image"
  fi
  if ((image_status != 0)); then return "$image_status"; fi
  "$CVL_SSH" "$address" sudo -n install -d -m 0755 "$bundle/image"
  tar -C "$scratch/image" -cf - kernel root.ext4 image.json |
    "$CVL_SSH" "$address" sudo -n tar -xf - -C "$bundle/image"

  step='start the microVM worker with the installed daemon and enrolled identity'
  # Allow the impossible-placement check to request both ephemeral CPU slots.
  jq -cn --arg org "$org" --arg project "$project" --arg path "$bundle/image" '
    {vcpus:2,memoryMib:256,
     images:[{project:{organisationId:$org,projectId:$project},name:"priority-trial",directory:$path}]}' |
    "$CVL_SSH" "$address" sudo -n sh -ec 'umask 077; cat >"$1"' sh "$bundle/worker.json"
  "$CVL_SSH" "$address" sudo -n systemd-run --unit=cvl-acceptance-microvm --property=Delegate=yes \
    /usr/lib/canaveral-core/canaverald microvm-host --state-dir "$state" --config "$bundle/worker.json" >/dev/null

  step='run the priority checks'
  cli key create priority-trial --ephemeral-use | jq -er .token >"$scratch/agent-key"
  bash "${CVL_MASK:?}" <"$scratch/agent-key"
  node "$here/group-K.mjs" "$org" "$project" "$host" "$address" "$scratch" "$scratch/agent-key"
}
