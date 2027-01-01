import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { checked, inputs, licenses, programs } from './runtime-containers.mjs';

const at = (path) => fileURLToPath(new URL(path, import.meta.url));
const read = (path) => readFileSync(at(path), 'utf8');
const pins = JSON.parse(read('../../../core/compute/backends/container/runtime-pins.json'));
const own = JSON.parse(read('runtime-containers.json'));
const system = '../../mkosi.profiles/daemon/mkosi.extra/usr/lib/systemd';
const workers = ['network', 'mesh', 'keeper', 'containerd', 'executor'];

function folder(t) {
  const dir = mkdtempSync(join(tmpdir(), 'runtime-containers-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return {
    dir,
    write(name, data = '', mode = 0o644) {
      mkdirSync(dirname(join(dir, name)), { recursive: true });
      writeFileSync(join(dir, name), data, { mode });
    },
  };
}

test('a release gets the programs that Canaveral pins, with the sources of the same versions', () => {
  for (const [arch, processor] of [
    ['arm64', 'aarch64'],
    ['x86-64', 'x86_64'],
  ]) {
    const { engine, runc, sources } = inputs(arch, pins, own);
    assert.deepEqual([engine, runc], pins[processor].slice(0, 2));
    assert.ok(sources.length > 2);
    for (const { url, sha256, bytes } of [engine, runc, ...sources]) {
      assert.match(url, /^https:\/\//);
      assert.match(sha256, /^[0-9a-f]{64}$/);
      assert.ok(bytes > 0);
    }
  }
  assert.throws(() => inputs('riscv64', pins, own), /No pinned containerd for riscv64/);
  assert.throws(() => inputs('constructor', pins, own), /No pinned/);
  const old = own.sources.map((source) => ({ ...source, version: '0' }));
  assert.throws(() => inputs('arm64', pins, { sources: old }), /no source of containerd/);
});

test('a download that is not the pinned file is refused', () => {
  const content = Buffer.from('program');
  const pin = {
    url: 'https://example.com/a',
    bytes: content.length,
    sha256: createHash('sha256').update(content).digest('hex'),
  };
  assert.equal(checked(pin, content), content);
  assert.throws(() => checked(pin, Buffer.from('another')), /is not the pinned file/);
  assert.throws(() => checked({ ...pin, bytes: 3 }, content), /is not the pinned file/);
});

test('each license text is there once, with everybody who uses it', () => {
  const text = licenses([
    { owner: 'one', text: 'MIT\n' },
    { owner: 'two', text: 'BSD' },
    { owner: 'three', text: '\nMIT' },
    { owner: 'one', text: 'MIT' },
  ]);
  assert.equal(text.match(/MIT/g).length, 1);
  assert.match(text, /\none, three\n\nMIT\n/);
  assert.match(text, /\ntwo\n\nBSD\n/);
});

test('the check wants every program, and on a machine in a cluster also what runs them', (t) => {
  const { dir, write } = folder(t);
  write(
    'check',
    read('runtime-containers.check').replaceAll(/(?<![\w}])\/(?=(?:usr|var|run)\/)/g, `${dir}/`),
  );
  const bin = 'usr/lib/canaveral-runtimes/containers/bin';
  const works = `#!/bin/sh\necho "\${0##*/} $*" >> ${dir}/ran\n`;
  for (const name of programs) {
    write(`${bin}/${name}`, works, 0o755);
  }
  // Time passes with each look, so nothing here waits.
  write('now', '0');
  write(
    'bin/date',
    `#!/bin/sh\nnow=$(($(cat ${dir}/now) + 1))\necho $now > ${dir}/now\necho $now\n`,
    0o755,
  );
  write('bin/sleep', '#!/bin/sh\n', 0o755);
  write('bin/timeout', '#!/bin/sh\nshift\nexec "$@"\n', 0o755);
  write(
    'bin/systemctl',
    `#!/bin/sh\nfor unit; do :; done\n[ -e "${dir}/up-$unit" ] || exit 3\n`,
    0o755,
  );
  const check = () =>
    spawnSync('sh', [join(dir, 'check')], {
      encoding: 'utf8',
      env: { PATH: `${join(dir, 'bin')}:${process.env.PATH}` },
    });
  assert.equal(check().status, 0);
  for (const name of programs) {
    assert.match(readFileSync(join(dir, 'ran'), 'utf8'), new RegExp(`^${name} `, 'm'));
  }
  // In a cluster, but this system has no canaverald.
  write('var/lib/canaveral-core/node-enrolment.json');
  assert.equal(check().status, 0);
  write('usr/lib/systemd/system/canaveral-containerd.service');
  const refuses = (why) => {
    const { status, stderr } = check();
    assert.equal(status, 1);
    assert.match(stderr, why);
  };
  refuses(/containerd does not answer/);
  write('up-canaveral-containerd.service');
  refuses(/the executor does not stay up/);
  write('up-canaveral-executor.service');
  assert.equal(check().status, 0);
  // One that ends and starts again is up at some looks and not at others.
  const looks = readFileSync(join(dir, 'bin/systemctl'), 'utf8');
  write(
    'bin/systemctl',
    `${looks}[ "$unit" != canaveral-executor.service ] || [ $(($(cat ${dir}/now) % 4)) != 0 ]\n`,
  );
  refuses(/the executor does not stay up/);
  write('bin/systemctl', looks);
  write(`${bin}/ctr`, `${works}[ "$1" = --version ]\n`, 0o755);
  refuses(/containerd does not answer/);
  for (const name of programs) {
    write(`${bin}/ctr`, works, 0o755);
    write(`${bin}/${name}`, '#!/bin/sh\nexit 1\n', 0o755);
    assert.notEqual(check().status, 0, name);
    write(`${bin}/${name}`, works, 0o755);
  }
});

test('the services for workloads only start on a machine in a cluster that has a runtime', () => {
  const preset = read(`${system}/system-preset/15-canaveral-daemon.preset`);
  assert.match(preset, /^disable nftables\.service$/m);
  for (const name of workers) {
    assert.match(preset, new RegExp(`^enable canaveral-${name}\\.service$`, 'm'));
    const settings = read(`${system}/system/canaveral-${name}.service.d/10-runtimes.conf`);
    assert.deepEqual(
      [...settings.matchAll(/^ConditionPathExists=(.*)$/gm)].map((match) => match[1]),
      ['/usr/lib/canaveral-runtimes', '/var/lib/canaveral-core/node-enrolment.json'],
      name,
    );
    assert.match(
      settings,
      /^Environment=CANAVERAL_RUNTIME_DIRECTORY=\/usr\/lib\/canaveral-runtimes$/m,
    );
  }
  assert.deepEqual(
    readdirSync(at(`${system}/system`)).filter((name) => name.endsWith('.service.d')).length,
    workers.length + 1,
  );
});

test('canaverald hears where the services are only when they can run', (t) => {
  const { dir, write } = folder(t);
  write(
    'workloads',
    read('../../mkosi.profiles/daemon/mkosi.extra/usr/lib/canaveral-os/workloads').replaceAll(
      /(?<![\w}])\/(?=(?:usr|var|run)\/)/g,
      `${dir}/`,
    ),
  );
  const settings = join(dir, 'run/canaveral-os/workloads.env');
  const run = () => {
    const { status, stderr } = spawnSync('sh', [join(dir, 'workloads')], { encoding: 'utf8' });
    assert.equal(status, 0, stderr);
    return existsSync(settings);
  };
  assert.equal(run(), false);
  write('var/lib/canaveral-core/node-enrolment.json');
  assert.equal(run(), false);
  mkdirSync(join(dir, 'usr/lib/canaveral-runtimes'), { recursive: true });
  assert.equal(run(), true);
  const given = Object.fromEntries(
    readFileSync(settings, 'utf8')
      .trimEnd()
      .split('\n')
      .map((line) => line.split('=')),
  );
  assert.equal(given.CANAVERAL_CORE_MESH_ADVERTISE, 'auto');
  // The same sockets that the services make.
  const fixture = (name) => read(`../../../apps/daemon/install/fixtures/canaveral-${name}.service`);
  for (const [variable, name] of [
    ['CANAVERAL_HOST_EXECUTOR_SOCKET', 'executor'],
    ['CANAVERAL_CORE_MESH_SOCKET', 'mesh'],
  ]) {
    assert.ok(fixture(name).includes(given[variable].slice(dir.length)), variable);
  }
  // A machine that leaves its cluster does not keep them.
  rmSync(join(dir, 'var/lib/canaveral-core/node-enrolment.json'));
  assert.equal(run(), false);
});
