import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const output = join(process.env.RUNNER_TEMP, 'cvl-upgrade-build');
mkdirSync(output, { mode: 0o700 });
const paths = ['Cargo.toml', 'Cargo.lock', 'src/apps/daemon/src/limits.rs'];
const [manifest, lock, limits] = paths.map(path => readFileSync(path, 'utf8'));
const current = manifest.match(/^version = "(\d+\.\d+\.\d+)"$/m)?.[1];
if (!current || !limits.includes('connections: 512,')) throw new Error('Review the pinned rehearsal inputs');
const [major, minor, patch] = current.split('.').map(Number);
const nextVersion = [major, minor, patch + 1].join('.');
const updatedLock = lock.split('[[package]]').map(block => /^\s*name = "canaveral/m.test(block) && !/^source = /m.test(block)
  ? block.replace(`version = "${current}"`, `version = "${nextVersion}"`) : block).join('[[package]]');
copyFileSync('target/debug/canaverald', join(output, 'canaverald-old'));
try {
  writeFileSync(paths[0], manifest.replace(`version = "${current}"`, `version = "${nextVersion}"`));
  writeFileSync(paths[1], updatedLock);
  writeFileSync(paths[2], limits.replace('connections: 512,', 'connections: 8,'));
  const built = spawnSync('cargo', ['build', '--locked', '-p', 'canaverald', '--features', 'lab-acme-authority'], { stdio: 'inherit' });
  if (built.status !== 0) throw new Error('Could not build the upgrade candidate');
  const next = join(output, 'canaverald-next');
  copyFileSync('target/debug/canaverald', next);
  if (spawnSync('strip', ['--strip-debug', next], { stdio: 'inherit' }).status !== 0) throw new Error('Could not strip the upgrade candidate');
  writeFileSync(join(output, 'version'), nextVersion);
} finally {
  paths.forEach((path, index) => writeFileSync(path, [manifest, lock, limits][index]));
  copyFileSync(join(output, 'canaverald-old'), 'target/debug/canaverald');
}
