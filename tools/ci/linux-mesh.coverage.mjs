export const rustRuns = [
  {
    job: 'core/linux-mesh-wire',
    command: 'bash tools/lab/mesh/test-linux.sh',
    inventoryCommand: 'cargo test -p canaveral-mesh --lib --features linux-wire-tests --locked',
    targets: ['canaveral_mesh'],
    explicitIgnored: [
      'linux::host_link::tests::host_socket_mesh_reaches_its_peer_and_drops_what_an_ended_grant_left_queued',
      'linux::host_link::tests::a_bridge_filter_that_another_program_turned_on_goes_off_again',
      'linux::native::qualification::linux_kernel_preflight',
      'linux::native::qualification::linux_wire_fixture',
    ],
    platformJob: true,
  },
  {
    job: 'core/linux-mesh-wire',
    command: 'cargo test -p canaverald --locked --test mesh_linux_wire -- --ignored --nocapture',
    inventoryCommand: 'cargo test -p canaverald --locked --test mesh_linux_wire',
    targets: ['mesh_linux_wire'],
    explicitIgnored: [
      'enrolled_daemons_enforce_mesh_on_the_wire',
      'enrolled_daemons_mesh_over_their_hosts_own_sockets',
    ],
    platformJob: true,
  },
];

export const nodeRuns = [
  {
    job: 'core/linux-mesh-wire',
    command: 'node --test tools/ci/linux-mesh-fixture.test.mjs',
    files: ['tools/ci/linux-mesh-fixture.test.mjs'],
    target: 'linux-mesh-fixture',
    platformJob: true,
  },
];

export function derive(add, rustMembers) {
  const file = 'src/core/cluster/mesh/src/linux/native.rs';
  const operations = new Set();
  for (const name of ['LinuxAdapter', 'LinuxClock', 'LinuxConfig']) {
    for (const method of rustMembers(file, `impl ${name}\\b`, /^    pub fn (\w+)\b/gm)) {
      operations.add(`${name}.${method}`);
    }
  }
  for (const [trait, type] of [
    ['Adapter', 'LinuxAdapter'],
    ['ContinuousClock', 'LinuxClock'],
  ]) {
    for (const method of rustMembers(file, `impl ${trait} for ${type}\\b`, /^    fn (\w+)\b/gm)) {
      operations.add(`${type}.${method}`);
    }
  }
  add('mesh-linux-operation', [...operations]);
}
