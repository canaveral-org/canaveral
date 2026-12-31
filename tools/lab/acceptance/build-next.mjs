import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const output = join(process.env.RUNNER_TEMP, 'cvl-upgrade-build');
mkdirSync(output, { mode: 0o700 });
const paths = [
  'Cargo.toml',
  'Cargo.lock',
  'src/apps/daemon/src/limits.rs',
  'src/core/cluster/placement/src/settings.rs',
];
const retention = 'default: 14, minimum: 1, maximum: 365';
const budget = 'default: 20, minimum: 0, maximum: 100';
const [manifest, lock, limits, settings] = paths.map((path) => readFileSync(path, 'utf8'));
const current = manifest.match(/^version = "(\d+\.\d+\.\d+)"$/m)?.[1];
if (
  !current ||
  !limits.includes('connections: 512,') ||
  !limits.includes('watch_streams: 128,') ||
  [retention, budget].some((line) => settings.split(line).length !== 2)
) {
  throw new Error('Review the pinned rehearsal inputs');
}
const [major, minor, patch] = current.split('.').map(Number);
const nextVersion = [major, minor, patch + 1].join('.');
const updatedLock = lock
  .split('[[package]]')
  .map((block) =>
    /^\s*name = "canaveral/m.test(block) && !/^source = /m.test(block)
      ? block.replace(`version = "${current}"`, `version = "${nextVersion}"`)
      : block,
  )
  .join('[[package]]');
copyFileSync('target/debug/canaverald', join(output, 'canaverald-old'));
try {
  writeFileSync(paths[0], manifest.replace(`version = "${current}"`, `version = "${nextVersion}"`));
  writeFileSync(paths[1], updatedLock);
  writeFileSync(
    paths[2],
    limits
      .replace('connections: 512,', 'connections: 8,')
      .replace('watch_streams: 128,', 'watch_streams: 8,'),
  );
  // The registry's own defaults change as well, as a release could do.
  writeFileSync(
    paths[3],
    settings
      .replace(retention, retention.replace('14', '21'))
      .replace(budget, budget.replace('20', '25')),
  );
  const built = spawnSync(
    'cargo',
    ['build', '--locked', '-p', 'canaverald', '--features', 'lab-acme-authority'],
    { stdio: 'inherit' },
  );
  if (built.status !== 0) {
    throw new Error('Could not build the upgrade candidate');
  }
  const next = join(output, 'canaverald-next');
  copyFileSync('target/debug/canaverald', next);
  if (spawnSync('strip', ['--strip-debug', next], { stdio: 'inherit' }).status !== 0) {
    throw new Error('Could not strip the upgrade candidate');
  }
  writeFileSync(join(output, 'version'), nextVersion);
} finally {
  for (const [index, path] of paths.entries()) {
    writeFileSync(path, [manifest, lock, limits, settings][index]);
  }
  copyFileSync(join(output, 'canaverald-old'), 'target/debug/canaverald');
}
