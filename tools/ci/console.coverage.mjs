// Canaveral Console is its own Cargo workspace, so its tests are listed only in
// its own job: the central check runs on the core's toolchain. The
// `snapshot` target has no test harness to list; `cargo test` runs it.
export const runners = { 'core/console': ['ubuntu-24.04', 'macos-26'], 'core/console-app': ['macos-26'] };
export const rustRuns = [{
  job: 'core/console',
  command: 'cargo test --locked --features daemon-integration',
  cwd: 'src/apps/console',
  targets: ['canaveral_console', 'boundaries', 'accessibility', 'announcements', 'app_menu', 'session', 'window', 'sign_in', 'profiles', 'links', 'setup', 'live', 'local_ports', 'dialogs', 'invitations', 'installation', 'organisations', 'nodes', 'cluster_map', 'control', 'join', 'placement', 'members', 'projects', 'project_canvas', 'keys', 'services', 'new_service', 'service_panel', 'vms', 'queue', 'routes', 'databases', 'start', 'versions'],
  platformJob: true,
}, {
  // Replacing an app needs the tools of macOS. On Linux these tests are ignored.
  job: 'core/console-app',
  command: 'cargo test --locked --lib update::tests',
  cwd: 'src/apps/console',
  targets: ['canaveral_console'],
  platformJob: true,
  localCheck: true,
}];
// The app bundle, with the tools that only a Mac has. No hosted job runs it: the
// Console app workflow builds and checks the real bundle.
export const nodeRuns = [{
  job: 'core/console-app',
  files: ['tools/release/console-app.macos.test.mjs'],
  target: 'console-app',
  platformJob: true,
  localCheck: true,
}];
