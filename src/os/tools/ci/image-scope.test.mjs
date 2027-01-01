import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('./image-scope.sh', import.meta.url));

test('only changes that cannot reach an image skip the image build', (t) => {
  const repository = mkdtempSync(join(tmpdir(), 'image-scope-'));
  t.after(() => rmSync(repository, { recursive: true, force: true }));
  const git = (...args) =>
    execFileSync(
      'git',
      [
        '-c',
        'user.name=Test',
        '-c',
        'user.email=test@example.invalid',
        '-c',
        'commit.gpgsign=false',
        '-c',
        'core.hooksPath=/dev/null',
        ...args,
      ],
      { cwd: repository },
    );
  git('init', '-q');
  git('commit', '-q', '--allow-empty', '-m', 'start');
  const scope = (...paths) => {
    for (const path of paths) {
      mkdirSync(dirname(join(repository, path)), { recursive: true });
      writeFileSync(join(repository, path), `${Math.random()}`);
    }
    git('add', '-A');
    git('commit', '-q', '-m', 'change');
    return execFileSync('sh', [script, 'HEAD^1'], { cwd: repository, encoding: 'utf8' }).trim();
  };
  assert.equal(scope('src/os/README.md', 'src/os/tools/build/debian-os.test.mjs'), 'image=false');
  assert.equal(
    scope(
      'src/os/docs/a/map.svg',
      'src/os/Release Notes.md',
      'src/os/docs/Release Assets/overview.md',
      'src/os/docs/café.md',
    ),
    'image=false',
  );
  // The rest of Canaveral has checks of its own.
  assert.equal(
    scope(
      'Cargo.lock',
      'src/apps/daemon/src/main.rs',
      '.github/workflows/core.yaml',
      'tools/build/new.mjs',
    ),
    'image=false',
  );
  assert.equal(scope('README.md', 'src/os/lab/lib.sh'), 'image=true');
  for (const path of [
    ...[
      'mkosi.conf',
      'mkosi.extra/usr/lib/canaveral-os/health',
      'tools/build/debian-os/drivers.mjs',
      'something/new',
      'mkosi.extra/usr/lib/a.test.mjs',
      'mkosi.extra/usr/share/notes.md',
      'new.conf',
      'mkosi.extra/some notes.md',
      'a name with spaces',
    ].map((name) => `src/os/${name}`),
    'src/core/compute/backends/container/runtime-pins.json',
    '.github/workflows/os.yaml',
    '.github/workflows/os-dev-build.yaml',
  ]) {
    assert.equal(scope(path), 'image=true', path);
  }
  assert.equal(scope('src/os/mkosi.extra/a\tb'), 'image=true');
  // An unknown base must stop the check instead of skipping the image.
  assert.notEqual(spawnSync('sh', [script, 'missing'], { cwd: repository }).status, 0);
});

test('the builder never brings packages that are newer than the snapshot', () => {
  const workflow = readFileSync(
    new URL('../../../../.github/workflows/os.yaml', import.meta.url),
    'utf8',
  );
  assert.match(workflow, /\n {6}image: debian@sha256:[0-9a-f]{64}\n/);
});

test('the required check fails unless the image and its programs passed or were not needed', (t) => {
  const workflow = readFileSync(
    new URL('../../../../.github/workflows/os.yaml', import.meta.url),
    'utf8',
  );
  const lines = /\n {8}run: \|\n((?: {10}.*\n?)+)$/.exec(workflow)[1];
  const matrix = [...workflow.matchAll(/\{\s*arch: ([\w-]+),\s*trial: (\w+),/g)].map(
    ([, arch, trial]) => `${trial}-${arch}`,
  );
  assert.equal(matrix.length, 10);
  const cwd = mkdtempSync(join(tmpdir(), 'os-ci-'));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  mkdirSync(join(cwd, 'passed'));
  for (const name of matrix) {
    writeFileSync(join(cwd, 'passed', name), '');
  }
  const passes = (SOURCE, NEEDED, RUST, IMAGE) =>
    spawnSync('bash', ['-e', '-c', lines], {
      cwd,
      env: { ...process.env, SOURCE, NEEDED, RUST, IMAGE },
    }).status === 0;
  assert.ok(passes('success', 'true', 'success', 'success'));
  assert.ok(passes('success', 'false', 'skipped', 'skipped'));
  for (const result of ['failure', 'cancelled', 'skipped']) {
    assert.ok(!passes('success', 'true', 'success', result), `image ${result}`);
    assert.ok(!passes('success', 'true', result, 'success'), `Rust ${result}`);
  }
  assert.ok(!passes('failure', '', 'skipped', 'skipped'));
  assert.ok(!passes('success', '', 'skipped', 'skipped'));
  // GitHub can call a matrix a success although one of its jobs never ran.
  for (const name of matrix) {
    rmSync(join(cwd, 'passed', name));
    assert.ok(!passes('success', 'true', 'success', 'success'), name);
    assert.ok(passes('success', 'false', 'skipped', 'skipped'));
    writeFileSync(join(cwd, 'passed', name), '');
  }
});
