#!/usr/bin/env bash
set -euo pipefail

CNV_CONTAINER_FIXTURE_LOGS=1
# The database case unpacks the PostgreSQL image.
CNV_CONTAINER_FIXTURE_CACHE=2G
source tools/ci/container-fixture.sh

cc -std=c17 -O2 -Wall -Wextra -Werror -static -o "$downloads/host-http" \
  src/core/compute/backends/container/tests/fixtures/host_http.c
sudo install -m 0755 -- "$downloads/host-http" "$fixture/host-http"

# An application on SQLite, from the sources that the store is built with.
sqlite=$(cargo metadata --format-version 1 --locked |
  jq -er '.packages[] | select(.name == "libsqlite3-sys").manifest_path')
sqlite=${sqlite%/Cargo.toml}/sqlite3
cc -O2 -DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION -c -o "$downloads/sqlite3.o" "$sqlite/sqlite3.c"
cc -std=c17 -O2 -Wall -Wextra -Werror -D_POSIX_C_SOURCE=200809L -I"$sqlite" -static -o "$downloads/sqlite-app" \
  src/core/compute/backends/container/tests/fixtures/sqlite_app.c "$downloads/sqlite3.o" -lm
sudo install -m 0755 -- "$downloads/sqlite-app" "$fixture/sqlite-app"

# The pinned PostgreSQL image, by the digests in the recipe. The fixture's own
# registry serves it, because the cases run without a way out.
recipe=src/core/compute/backends/container/domain/src/postgresql.rs
pin() {
  sed -n "s/^const $1: &str = \"sha256:\([0-9a-f]\{64\}\)\";\$/\1/p" "$recipe"
}
case $(uname -m) in aarch64) image=$(pin ARM64) ;; x86_64) image=$(pin AMD64) ;; esac
# A mirror, because Docker Hub counts what one address downloads.
mirror=https://mirror.gcr.io/v2/library/postgres
mkdir -- "$downloads/postgresql"
fetch_image() {
  curl --fail --silent --show-error --location --retry 2 --max-time 300 \
    --header 'Accept: application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json' \
    --output "$downloads/postgresql/$1-$3" "$mirror/$2/sha256:$3"
  printf '%s  %s\n' "$3" "$downloads/postgresql/$1-$3" | sha256sum --check --quiet
}
fetch_image index manifests "$(pin INDEX)"
fetch_image manifest manifests "$image"
for blob in $(jq -er '.config.digest, .layers[].digest' "$downloads/postgresql/manifest-$image"); do
  fetch_image blob blobs "${blob#sha256:}"
done
sudo cp -r -- "$downloads/postgresql" "$fixture/postgresql"

# Through a file: Node can crash while it reads a pipe that Cargo still writes to.
cargo test -p canaverald --features native-host-fixture --lib --bin canaverald --locked --no-run --message-format=json-render-diagnostics > "$downloads/messages.json"
test_bins=$(
  node -e '
    const messages = require("node:fs").readFileSync(process.argv[1], "utf8").trim().split("\n").map(line => JSON.parse(line));
    for (const kind of ["bin", "lib"]) {
      const target = messages.find(message => message.reason === "compiler-artifact" &&
        message.target.name === "canaverald" && message.target.kind.includes(kind) &&
        message.profile.test && message.executable);
      if (!target) process.exit(1);
      console.log(target.executable);
    }
  ' "$downloads/messages.json"
)
{ read -r test_bin; read -r lib_test_bin; } <<<"$test_bins"
# The private bind mount must also be visible to this fixture's containerd.
# Neither the controller nor another service can choose the source path.
sudo install -d -m 0700 -- "$fixture/service-mounts"
sudo mount --bind "$fixture/service-mounts" "$fixture/service-mounts"
sudo mount --make-private "$fixture/service-mounts"
# An upgrade stops the engine and starts the new one while containers run. A
# case asks for that with a file, and waits until the file is gone.
restart_engine_on_request() {
  while grep -qx "$1" <<<"$(jobs -pr)"; do
    if sudo test -e "$fixture/restart-engine"; then
      sudo -n kill -TERM "$engine"
      wait "$engine" || true
      start_container_engine
      sudo rm -- "$fixture/restart-engine"
    fi
    sleep 0.2
  done
  wait "$1"
}
for case_name in \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_stops_when_its_control_grants_end \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_reopens_its_managed_volume_after_exit \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_reopens_its_managed_volume_after_an_executor_restart \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_ends_at_its_deadline_without_an_executor \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_that_its_keeper_ended_reports_no_exit \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_ends_by_itself_when_its_service_is_stopped \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_goes_on_when_its_executor_restarts \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_sees_its_managed_volume_grow \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_fills_its_managed_volume_and_goes_on \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_host_runs_a_postgresql_database_and_keeps_its_data \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_host_keeps_a_sqlite_database_through_crashes_and_a_new_version
do
  # Match the fixture's distinct owner even if a later case fails.
  case $case_name in
    *::enrolled_container_reopens_its_managed_volume_after_exit)
      namespace=org-00000000000000000000000000000002 ;;
    *::enrolled_container_reopens_its_managed_volume_after_an_executor_restart)
      namespace=org-00000000000000000000000000000003 ;;
    *::enrolled_container_ends_by_itself_when_its_service_is_stopped)
      namespace=org-00000000000000000000000000000004 ;;
    *::enrolled_container_ends_at_its_deadline_without_an_executor)
      namespace=org-00000000000000000000000000000005 ;;
    *::enrolled_container_that_its_keeper_ended_reports_no_exit)
      namespace=org-00000000000000000000000000000006 ;;
    *::enrolled_container_goes_on_when_its_executor_restarts)
      namespace=org-00000000000000000000000000000007 ;;
    *::enrolled_container_sees_its_managed_volume_grow)
      namespace=org-00000000000000000000000000000008 ;;
    *::enrolled_container_fills_its_managed_volume_and_goes_on)
      namespace=org-00000000000000000000000000000009 ;;
    *::enrolled_host_runs_a_postgresql_database_and_keeps_its_data)
      namespace=org-0000000000000000000000000000000a ;;
    *::enrolled_host_keeps_a_sqlite_database_through_crashes_and_a_new_version)
      namespace=org-0000000000000000000000000000000c ;;
  esac
  # The calls of these cases nest deeper than the 2 MiB of a test thread.
  sudo -n env RUST_MIN_STACK=4194304 "CNV_CONTAINER_FIXTURE=$CNV_CONTAINER_FIXTURE" unshare --net -- sh -ec '
    ip link set lo up
    sysctl -qw net.ipv4.ip_forward=1 net.ipv4.conf.default.rp_filter=0 net.ipv4.conf.all.rp_filter=0
    if test -f /proc/sys/net/bridge/bridge-nf-call-iptables; then
      sysctl -qw net.bridge.bridge-nf-call-iptables=0
    fi
    exec "$1" --exact "$2" --ignored --nocapture
  ' fixture "$test_bin" "$case_name" &
  restart_engine_on_request "$!"
  check_container_fixture_cleanup
done

for ingress_case in \
  node_enrolment::executor::worker::ingress::native::routed_ingress_admits_exact_ports_and_withdraws_before_address_reuse \
  node_enrolment::executor::worker::ingress::native::routed_ingress_expires_a_missed_revocation_and_reopens_only_retained_backends
do
  # The ingress driver refuses the default limits under a 1024 descriptor limit.
  sudo -n env CNV_INGRESS_FIXTURE=1 unshare --net -- sh -ec '
    ulimit -n 65536
    ip link set lo up
    if test -f /proc/sys/net/bridge/bridge-nf-call-iptables; then
      sysctl -qw net.bridge.bridge-nf-call-iptables=0
    fi
    exec "$1" --exact "$2" --ignored --nocapture
  ' fixture "$test_bin" "$ingress_case"
done

sudo -n env HOME=/root unshare --net -- sh -ec '
  ip link set lo up
  exec "$1" --exact "$2" --ignored --nocapture
' fixture "$test_bin" node_enrolment::control::tests::a_volume_moves_over_the_cluster_network

"$test_bin" node_enrolment::executor::worker::ingress::tests:: --ignored

# Mounted volumes: a full disk under one, one left paused, a restored one, and
# one that a control node restored from a backup takes over.
# Their mounts end with their namespace.
sudo -n unshare --mount --propagation private -- "$lib_test_bin" --ignored --test-threads 1 \
  storage_host::local::service::linux::native::

# The keeper as root, with groups and processes of its own.
sudo -n "$test_bin" host_keeper::native::the_keeper_ --ignored
sudo -n "$test_bin" host_keeper::native::a_lost_keeper_ --ignored
# With the guest's own systemd.
sudo -n "$test_bin" host_keeper::native::the_installed_service_ --ignored

# The executor as root, with callers under other accounts.
sudo -n "$test_bin" --exact node_enrolment::executor::socket::tests::only_the_daemons_account_gets_through --ignored

# This one needs the guest's own systemd, on the system bus.
sudo -n "$test_bin" --exact node_enrolment::supervisor::linux::tests::systemd_moves_the_exact_process_into_its_vm_scope --ignored
