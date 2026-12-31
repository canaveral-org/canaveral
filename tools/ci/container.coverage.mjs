export const rustRuns = [
  {
    job: 'core/container',
    command: 'cargo test -p canaveral-container --lib --test runtime_pins --locked',
    targets: ['canaveral_container', 'runtime_pins'],
    platformJob: true,
  },
  {
    job: 'core/container-native',
    command: 'cargo test -p canaveral-container --lib --locked',
    targets: ['canaveral_container'],
    platformJob: true,
  },
  {
    job: 'core/container-native',
    command: 'source tools/ci/container-fixture.sh',
    inventoryCommand:
      'cargo test -p canaveral-container --features native-fixture --lib --example directory-replica --locked',
    targets: ['canaveral_container', 'directory-replica'],
    platformJob: true,
  },
  {
    job: 'core/container-native',
    command:
      'cargo test -p canaveral-container --features native-fixture --test containerd_native --locked',
    targets: ['containerd_native'],
    customTargets: ['containerd_native'],
    requiredSetup: { containerd_native: ['CNV_CONTAINER_FIXTURE'] },
    platformJob: true,
  },
  {
    job: 'core/container-native',
    command:
      'cargo test -p canaveral-container --features native-fixture --test containerd_native --locked -- --after-reboot',
    inventoryCommand:
      'cargo test -p canaveral-container --features native-fixture --test containerd_native --locked',
    targets: ['containerd_native'],
    customTargets: ['containerd_native'],
    requiredSetup: { containerd_native: ['CNV_CONTAINER_FIXTURE'] },
    platformJob: true,
  },
  {
    job: 'core/container-native',
    command:
      'cargo test -p canaveral-container --lib --locked resolver_lookup_keeps_absolute_symlinks_under_task_root',
    targets: ['canaveral_container'],
    platformJob: true,
  },
  {
    job: 'core/container-native',
    command:
      'cargo test -p canaveral-container --lib --locked containment_requests_kill_even_when_freeze_fails',
    targets: ['canaveral_container'],
    platformJob: true,
  },
  {
    job: 'core/host-executor-vm',
    command: 'bash tools/ci/host-executor-vm-fixture.sh',
    inventoryCommand:
      'cargo test -p canaverald --features native-host-fixture --bin canaverald --locked',
    targets: ['canaverald-bin'],
    platformJob: true,
    explicitIgnored: [
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_vm_keeps_its_disk_and_reaches_its_project',
      'node_enrolment::control::renewal_tests::host_executor_native::machine::the_engine_and_the_system_image_are_on_this_host',
    ],
  },
  {
    job: 'core/host-executor-native',
    command: 'bash tools/ci/host-executor-fixture.sh',
    inventoryCommand:
      'cargo test -p canaverald --features native-host-fixture --bin canaverald --locked',
    targets: ['canaverald-bin'],
    platformJob: true,
    explicitIgnored: [
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_stops_when_its_control_grants_end',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_reopens_its_managed_volume_after_exit',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_reopens_its_managed_volume_after_an_executor_restart',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_host_runs_a_postgresql_database_and_keeps_its_data',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_ends_by_itself_when_its_service_is_stopped',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_ends_at_its_deadline_without_an_executor',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_that_its_keeper_ended_reports_no_exit',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_goes_on_when_its_executor_restarts',
      'host_keeper::native::the_keeper_ends_a_replica_that_nobody_renews',
      'host_keeper::native::a_lost_keeper_ends_every_replica_and_its_successor_knows_none',
      'host_keeper::native::the_installed_service_ends_every_replica_when_its_keeper_stops',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_sees_its_managed_volume_grow',
      'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_fills_its_managed_volume_and_goes_on',
      'node_enrolment::executor::socket::tests::only_the_daemons_account_gets_through',
      'node_enrolment::control::tests::a_volume_moves_over_the_cluster_network',
      'node_enrolment::executor::worker::ingress::native::routed_ingress_admits_exact_ports_and_withdraws_before_address_reuse',
      'node_enrolment::executor::worker::ingress::native::routed_ingress_expires_a_missed_revocation_and_reopens_only_retained_backends',
      'node_enrolment::executor::worker::ingress::tests::ingress_platform_retries_startup_after_a_local_failure',
      'node_enrolment::executor::worker::ingress::tests::obsolete_ingress_cleanup_rotates_past_a_held_row',
      'node_enrolment::executor::worker::ingress::tests::packet_gate_closes_no_later_than_the_reactor',
      'node_enrolment::supervisor::linux::tests::systemd_moves_the_exact_process_into_its_vm_scope',
    ],
  },
  {
    job: 'core/host-executor-native',
    command: 'bash tools/ci/host-executor-fixture.sh',
    inventoryCommand: 'cargo test -p canaverald --features native-host-fixture --lib --locked',
    targets: ['canaverald'],
    platformJob: true,
    explicitIgnored: [
      'storage_host::local::service::linux::native::a_volume_keeps_its_space_when_the_disk_of_its_node_is_full',
      'storage_host::local::service::linux::native::a_volume_that_lost_writes_stays_mounted_for_every_executor',
      'storage_host::local::service::linux::native::a_restored_control_node_takes_over_a_volume_that_is_still_mounted',
      'storage_host::local::service::linux::native::a_volume_left_paused_by_a_lost_executor_takes_writes_again',
      'storage_host::local::service::linux::native::a_service_that_has_to_stop_ends_the_pause_of_its_volume',
      'storage_host::local::service::linux::native::a_restored_volume_is_mounted_beside_the_one_it_came_from',
    ],
  },
];

export function derive(add, rustMembers) {
  const contract = 'src/core/compute/backends/container/src/lib.rs';
  const spec = 'src/core/compute/backends/container/src/spec.rs';
  const runtime = 'src/core/compute/backends/container/src/runtime.rs';
  const settled = 'src/core/compute/backends/container/src/runtime/settled.rs';
  const network = 'src/core/compute/backends/container/src/attached_network.rs';
  const publicMethods = /^    pub (?:async )?fn (\w+)\b/gm;
  const runtimeMethods = [runtime, settled].flatMap((file) =>
    rustMembers(file, 'impl Runtime\\b', publicMethods),
  );
  const watchdog = 'src/core/compute/backends/container/src/native/stop_watchdog.rs';
  add('container-operation', [
    ...rustMembers(contract, 'pub trait ContainerRuntime', /^    fn (\w+)\b/gm),
    ...runtimeMethods
      .filter((method) => method !== 'create_with_registry_images')
      .map((method) => 'Runtime.' + method),
    ...rustMembers(network, 'mod linux\\b', /^        pub fn (\w+)\b/gm).map(
      (method) => 'AttachedNetwork.' + method,
    ),
    ...rustMembers(watchdog, 'impl StopWatchdog\\b', publicMethods).map(
      (method) => 'StopWatchdog.' + method,
    ),
  ]);
  for (const [kind, type] of [
    ['container-lifecycle', 'Lifecycle'],
    ['container-readiness', 'Readiness'],
    ['container-effect', 'Effect'],
    ['container-outcome', 'Outcome'],
    ['container-refusal', 'Refusal'],
    ['container-error', 'Error'],
  ]) {
    add(kind, rustMembers(contract, `pub enum ${type}\\b`, /^    ([A-Z]\w*)[ {(,]/gm));
  }
  const keeper = 'src/core/compute/backends/container/src/keeper.rs';
  for (const [kind, type] of [
    ['container-keeper-call', 'Call'],
    ['container-keeper-refusal', 'Refusal'],
  ]) {
    add(kind, rustMembers(keeper, `pub enum ${type}\\b`, /^    ([A-Z]\w*)[ {(,]/gm));
  }
  const registry = 'src/core/compute/backends/container/src/registry.rs';
  const registryMethods = [
    'RegistryClient',
    'RegistryReference',
    'ResolvedImage',
    'PulledImage',
  ].flatMap((type) =>
    rustMembers(registry, 'impl ' + type + '\\b', publicMethods).map(
      (method) => type + '.' + method,
    ),
  );
  registryMethods.push(
    ...rustMembers(registry, 'pub trait RegistryCredentials', /^    fn (\w+)\b/gm).map(
      (method) => 'RegistryCredentials.' + method,
    ),
  );
  registryMethods.push(
    ...runtimeMethods
      .filter((method) => method === 'create_with_registry_images')
      .map((method) => 'Runtime.' + method),
  );
  add('registry-operation', registryMethods);
  add('registry-error', rustMembers(registry, 'pub enum PullError', /^    ([A-Z]\w*)[,(]/gm));
  add('registry-limit', rustMembers(registry, 'pub struct PullLimits', /^    pub (\w+):/gm));
  add('container-limit', rustMembers(spec, 'pub struct Limits\\b', /^    pub (\w+):/gm));
}
