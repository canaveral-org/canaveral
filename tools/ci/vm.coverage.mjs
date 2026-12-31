export const rustRuns = [
  {
    job: 'core/vm-driver',
    command:
      'cargo test -p canaveral-vm --features testing --lib --test contract --test apple_driver --locked',
    targets: ['canaveral_vm', 'contract', 'apple_driver'],
    platformJob: true,
  },
  {
    job: 'core/vm-linux',
    command:
      'cargo test -p canaveral-vm --features testing --lib --test linux_driver --test native --locked',
    targets: ['canaveral_vm', 'linux_driver', 'native'],
    customTargets: ['linux_driver'],
    platformJob: true,
  },
  {
    job: 'core/vm-firecracker',
    command: 'cargo test -p canaveral-vm --features testing --test firecracker_native --locked',
    targets: ['firecracker_native'],
    customTargets: ['firecracker_native'],
    requiredSetup: { firecracker_native: ['CNV_FC_STORE', 'CNV_FC_FIXTURE_NS'] },
    platformJob: true,
  },
  {
    job: 'core/microvm-native',
    command: 'bash tools/ci/microvm-fixture.sh',
    inventoryCommand: 'cargo test -p canaverald --test microvm_native --locked',
    targets: ['microvm_native'],
    platformJob: true,
    explicitIgnored: [
      'only_the_pinned_engine_is_installed',
      'a_command_returns_its_result_and_nothing_stays_behind',
      'processor_memory_and_disk_limits_hold',
      'a_microvm_ends_when_its_time_is_up_without_the_node',
      'a_killed_node_process_finds_its_microvm_again',
      'start_and_hang',
      'a_crashed_microvm_is_cleaned_up',
      'a_node_without_kvm_says_so_and_starts_nothing',
    ],
  },
  {
    job: 'core/microvm-native',
    command: 'bash tools/ci/microvm-fixture.sh',
    inventoryCommand: 'cargo test -p canaverald --test durable --locked',
    targets: ['durable'],
    platformJob: true,
    explicitIgnored: [
      'microvm_host::a_worker_runs_queued_microvms_and_leaves_nothing_behind',
      'microvm_host::a_worker_reports_the_time_of_each_microvm_start',
      'microvm_host::a_worker_ends_what_it_can_never_start_and_stops_after_a_new_join',
      'microvm_host::a_node_without_kvm_never_gets_a_microvm',
      'microvm_host::a_person_runs_one_command_in_a_microvm',
      'microvm_host::an_agent_is_told_when_its_microvm_worker_stops_polling',
      'microvm_host::removing_a_lost_worker_tells_its_agent_and_returns_quota',
      'microvm_host::an_agent_edits_files_and_runs_commands_in_its_microvm',
      'microvm_host::an_agent_pauses_its_microvm_and_finds_its_files_after_a_restart',
      'microvm_host::a_microvm_pauses_by_itself_before_its_time_is_over',
      'microvm_host::priority_trial_on_runner_pauses_and_reboots_the_same_lease',
    ],
  },
  {
    job: 'core/apple-helper',
    command: 'cargo test -p canaveral-vm --features testing --lib --test apple_native --locked',
    targets: ['canaveral_vm', 'apple_native'],
    customTargets: ['apple_native'],
    platformJob: true,
  },
];

export const swiftRuns = [
  {
    job: 'core/apple-helper',
    command:
      "swift test --package-path src/core/compute/backends/vm/providers/apple/helper --disable-sandbox --jobs 2 --filter 'SupervisorTests|ProtocolTests|WatchdogProcessTests'",
    target: 'CanaveralVMHelperTests',
    platformJob: true,
  },
];

export function derive(add, rustMembers, read) {
  const source = 'src/core/compute/backends/vm/src/lib.rs';
  add(
    'trait',
    rustMembers(source, 'pub trait Driver', /^    fn (\w+)\b/gm).map(
      (method) => `Driver.${method}`,
    ),
  );
  add(
    'limit',
    rustMembers(source, 'pub struct Limits', /^    pub (\w+):/gm).map(
      (field) => `VmLimits.${field}`,
    ),
  );
  const vocabulary = JSON.parse(read('src/core/compute/backends/vm/tests/contract-v1.json'));
  for (const [kind, name, key] of [
    ['state', 'VmState', 'vm_states'],
    ['state', 'StopOutcome', 'stop_outcomes'],
    ['state', 'WindowsPhase', 'windows_phases'],
    ['error', 'ErrorCode', 'error_codes'],
  ]) {
    const variants = rustMembers(source, `pub enum ${name}`, /^    ([A-Z]\w*),/gm);
    const wire = variants.map((variant) =>
      variant.replaceAll(/(?!^)[A-Z]/g, (letter) => `_${letter}`).toLowerCase(),
    );
    if (JSON.stringify([...wire].toSorted()) !== JSON.stringify([...vocabulary[key]].toSorted())) {
      throw new Error(`The VM golden wire vocabulary does not match ${name}`);
    }
    const prefix = kind === 'error' ? 'VmErrorCode' : name;
    add(
      kind,
      variants.map((variant) => `${prefix}.${variant}`),
    );
  }
  for (const name of ['Request', 'Reply']) {
    const variants = rustMembers(
      'src/core/compute/backends/vm/providers/apple/protocol.rs',
      `pub enum ${name}`,
      /^    ([A-Z]\w*)[ {(,]/gm,
    );
    add(
      'apple-message',
      variants.map((variant) => `${name}.${variant}`),
    );
  }
  const helper =
    'src/core/compute/backends/vm/providers/apple/helper/Sources/CanaveralVMHelperCore/Supervisor.swift';
  add(
    'apple-state',
    rustMembers(helper, 'public enum GuestState', /^    case ([\w, ]+)$/gm).flatMap((line) =>
      line.split(', '),
    ),
  );
  add('apple-refusal', rustMembers(helper, 'public enum PolicyError', /^    case (\w+) =/gm));
}
