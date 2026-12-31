// The Rust SDK. Its job lists its tests on each runner, because the stored
// session is Unix-only and its tests turn on every feature.
export const runners = { 'core/sdk': ['ubuntu-24.04', 'macos-15'] };
export const rustRuns = [
  {
    job: 'core/sdk',
    command: 'cargo test -p canaveral-sdk --locked',
    targets: [
      'canaveral_sdk',
      'client',
      'contract',
      'local_port',
      'machine',
      'transport',
      'exchanges',
      'types',
      'conformance',
      'stack',
    ],
    platformJob: true,
  },
  {
    // The generator, its drift check and the API reference it writes.
    job: 'core/sdk',
    command: 'cargo test -p canaveral-sdk-codegen --locked',
    targets: ['repository'],
    platformJob: true,
  },
  {
    // Stack files, which the SDK's clients read and apply.
    job: 'core/sdk',
    command: 'cargo test -p canaveral-stack --locked',
    targets: ['stack_file', 'stack_plan', 'stack_wire'],
    platformJob: true,
  },
];
