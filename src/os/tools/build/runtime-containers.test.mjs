import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  checkImage,
  checked,
  inputs,
  licenses,
  pinsFile,
  programs,
  unnamed,
} from './runtime-containers.mjs';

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

test('the pins come from the checkout that is named, this one, or the one of the lab', (t) => {
  const { dir, write } = folder(t);
  const file = 'src/core/compute/backends/container/runtime-pins.json';
  const at = (name) => join(dir, name);
  const find = (named) => pinsFile(named, at('os'), at('core'));
  assert.deepEqual(JSON.parse(readFileSync(pinsFile(''), 'utf8')), pins);
  write(`core/${file}`);
  assert.equal(find(''), at(`core/${file}`));
  write(`os/${file}`);
  assert.equal(find(''), at(`os/${file}`));
  // The pins of another checkout would not fit the canaverald from that one.
  assert.throws(() => find(at('other')), /No .*runtime-pins\.json in .*other$/);
  write(`other/${file}`);
  assert.equal(find(at('other')), at(`other/${file}`));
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

test('everything that a program names as a part of it needs a source', () => {
  const program = Buffer.from(
    'x\0go1.27.2\0/root/.cargo/registry/src/index-1f/rand-0.9.2/src/lib.rs\0rustc version 1.85.1 (4d)\0/rand-0.9.2/src/a.rs',
  );
  const sources = [
    { name: 'go', version: '1.27.2' },
    { name: 'rand', version: '0.9.2' },
    { name: 'rust', version: '1.85.1' },
  ];
  assert.deepEqual(unnamed(program, sources), []);
  assert.deepEqual(unnamed(program, [{ name: 'rand', version: '0.9.1' }]), [
    'go 1.27.2',
    'rust 1.85.1',
    'rand 0.9.2',
  ]);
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

test('the image for the check is complete and always the same', (t) => {
  const { dir } = folder(t);
  for (const [arch, architecture] of [
    ['arm64', 'arm64'],
    ['x86-64', 'amd64'],
  ]) {
    const [one, two] = ['one', 'two'].map((name) => {
      const file = join(dir, `${name}-${arch}.tar`);
      checkImage(arch, join(dir, name, arch), file);
      return file;
    });
    assert.deepEqual(readFileSync(one), readFileSync(two));
    const get = (path) => spawnSync('tar', ['-xO', '-f', one, `./${path}`]).stdout;
    const blob = ({ digest, size }) => {
      const content = get(`blobs/${digest.replace(':', '/')}`);
      assert.equal(content.length, size);
      assert.equal(digest, `sha256:${createHash('sha256').update(content).digest('hex')}`);
      return content;
    };
    const [named] = JSON.parse(get('index.json')).manifests;
    const name = named.annotations['io.containerd.image.name'];
    assert.ok(read('runtime-containers.check').includes(`\nimage=${name}\n`));
    const { config, layers } = JSON.parse(blob(named));
    const about = JSON.parse(blob(config));
    assert.equal(about.architecture, architecture);
    assert.deepEqual(about.rootfs.diff_ids, [layers[0].digest]);
    const { stdout } = spawnSync('tar', ['-t'], { input: blob(layers[0]), encoding: 'utf8' });
    assert.match(stdout, /^\.\/usr\/$/m);
    assert.match(stdout, /^\.\/lib64$/m);
  }
});

test('the check wants every program, and on a machine that runs work also its services', (t) => {
  const { dir, write } = folder(t);
  write(
    'check',
    read('runtime-containers.check').replaceAll(
      /(?<![\w}])\/(?=(?:usr|var|run|proc)\/)/g,
      `${dir}/`,
    ),
  );
  const bin = 'usr/lib/canaveral-runtimes/containers/bin';
  const works = `#!/bin/sh\necho "\${0##*/} $*" >> ${dir}/ran\n`;
  const version = '[ "$1" != --version ] || echo "containerd example.com/v2 v2.3.1 abc"\n';
  const good = (name) => works + (name === 'containerd' ? version : '');
  for (const name of programs) {
    write(`${bin}/${name}`, good(name), 0o755);
  }
  const receipt = 'usr/lib/canaveral-runtimes/containers/receipt.json';
  write(receipt, '{"version":"2.3.1","programs":{}}');
  // Time passes with each look, so nothing here waits.
  const now = `$(cut -d . -f 1 ${dir}/proc/uptime)`;
  write('proc/uptime', '100.52 90.11\n');
  write('bin/sleep', `#!/bin/sh\necho "$((${now} + $1)).52 90.11" > ${dir}/proc/uptime\n`, 0o755);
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
  // An image that has canaverald asks it about the files of the runtime.
  const daemon = 'usr/lib/canaveral-core/canaverald';
  write(
    daemon,
    `#!/bin/sh\n[ "$CANAVERAL_RUNTIME_DIRECTORY $*" = "${dir}/usr/lib/canaveral-runtimes host-runtime fetch" ] && [ ! -e ${dir}/damaged ]\n`,
    0o755,
  );
  assert.equal(check().status, 0);
  write('damaged');
  assert.notEqual(check().status, 0);
  rmSync(join(dir, 'damaged'));
  // The executor takes no containerd with another version than this one.
  for (const other of ['2.3.10', '2.3', '12.3.1']) {
    write(receipt, `{"version":"${other}","programs":{}}`);
    assert.notEqual(check().status, 0, other);
  }
  write(receipt, '{"version":"2.3.1","programs":{}}');
  write('run/canaveral-os/workloads.env');
  const refuses = (why) => {
    const { status, stderr } = check();
    assert.equal(status, 1);
    assert.match(stderr, why);
  };
  // They can only begin to start when the machine joins while this looks.
  write('run/canaveral-os/runtimes/recheck');
  assert.equal(check().status, 0);
  rmSync(join(dir, 'run/canaveral-os/runtimes/recheck'));
  const sleeps = readFileSync(join(dir, 'bin/sleep'), 'utf8');
  write(
    'bin/sleep',
    `${sleeps}[ ${now} -lt 110 ] || : >${dir}/run/canaveral-os/runtimes/recheck\n`,
  );
  assert.equal(check().status, 0);
  rmSync(join(dir, 'run/canaveral-os/runtimes/recheck'));
  write('bin/sleep', sleeps);
  for (const name of workers) {
    refuses(new RegExp(`canaveral-${name} does not stay up`));
    write(`up-canaveral-${name}.service`);
  }
  assert.equal(check().status, 0);
  // One that ends and starts again is up at some looks and not at others.
  const looks = readFileSync(join(dir, 'bin/systemctl'), 'utf8');
  for (const name of workers) {
    rmSync(join(dir, `up-canaveral-${name}.service`));
    refuses(new RegExp(`canaveral-${name} does not stay up`));
    write(`up-canaveral-${name}.service`);
    write(
      'bin/systemctl',
      `${looks}[ "$unit" != canaveral-${name}.service ] || [ $((${now} % 4)) != 0 ]\n`,
    );
    refuses(new RegExp(`canaveral-${name} does not stay up`));
    write('bin/systemctl', looks);
  }
  // Everything is up, and still no container starts.
  for (const part of ['images import', 'run']) {
    write(`${bin}/ctr`, `${works}case " $* " in *' ${part} '*) exit 1 ;; esac\n`, 0o755);
    refuses(/containerd cannot run a container/);
  }
  // A service that ends while the container runs counts too.
  const ends = `case " $* " in *' run '*) rm -f ${dir}/up-canaveral-executor.service ;; esac\n`;
  write(`${bin}/ctr`, works + ends, 0o755);
  refuses(/canaveral-executor does not stay up/);
  write('up-canaveral-executor.service');
  // What an earlier check left goes, and the next try works.
  const left = `case " $* " in
  *' containers delete '*) rm -f ${dir}/left ;;
  *' run '*) [ ! -e ${dir}/left ] ;;
esac\n`;
  write(`${bin}/ctr`, works + left, 0o755);
  write('left');
  assert.equal(check().status, 0);
  // A slow machine works too, and the check says so before its time is over.
  const waits = (seconds) =>
    `${works}echo "$((${now} + ${seconds})).52 90.11" > ${dir}/proc/uptime\n`;
  const since = () => Number.parseInt(readFileSync(join(dir, 'proc/uptime'), 'utf8'), 10);
  for (const [seconds, status] of [
    [6, 0],
    [14, 1],
  ]) {
    write(`${bin}/ctr`, waits(seconds), 0o755);
    const begun = since();
    assert.equal(check().status, status, `${seconds} seconds`);
    if (status === 0) {
      assert.ok(since() - begun < 30);
    }
  }
  for (const name of programs) {
    write(`${bin}/ctr`, good('ctr'), 0o755);
    write(`${bin}/${name}`, '#!/bin/sh\nexit 1\n', 0o755);
    assert.notEqual(check().status, 0, name);
    write(`${bin}/${name}`, good(name), 0o755);
  }
});

test('only canaverald starts the services for workloads', () => {
  const preset = read(`${system}/system-preset/15-canaveral-daemon.preset`);
  assert.match(preset, /^disable nftables\.service$/m);
  for (const name of workers) {
    assert.match(preset, new RegExp(`^disable canaveral-${name}\\.service$`, 'm'));
    const settings = read(`${system}/system/canaveral-${name}.service.d/10-runtimes.conf`);
    assert.match(settings, /^ConditionPathExists=\/run\/canaveral-os\/workloads\.env$/m);
    assert.match(
      settings,
      /^Environment=CANAVERAL_RUNTIME_DIRECTORY=\/usr\/lib\/canaveral-runtimes$/m,
    );
  }
  const core = read(`${system}/system/canaveral-core.service.d/15-workloads.conf`);
  assert.match(core, /^ExecStartPre=\+\/usr\/lib\/canaveral-os\/workloads$/m);
  assert.match(core, /^EnvironmentFile=-\/run\/canaveral-os\/workloads\.env$/m);
  // Their first start can take longer than the check has.
  for (const unit of ['canaveral-health', 'canaveral-os-runtimes-retry']) {
    const waits = read(`${system}/system/${unit}.service.d/15-workloads.conf`);
    assert.deepEqual(
      waits
        .match(/^After=(.*)$/m)[1]
        .split(' ')
        .toSorted(),
      workers.map((name) => `canaveral-${name}.service`).toSorted(),
    );
  }
  // The executor has to know what goes at the next start.
  const settings = read(`${system}/system/canaveral-executor.service.d/20-choice.conf`);
  assert.deepEqual(settings.match(/^Environment=.*$/gm), [
    'Environment=CANAVERAL_RUNTIME_CHOICE=/var/lib/canaveral-os/runtimes.conf',
    'Environment=CANAVERAL_RUNTIME_STOPPED=/run/canaveral-os/runtimes/stopped',
  ]);
});

test('a machine that has joined a cluster and has a runtime starts what runs work', (t) => {
  const { dir, write } = folder(t);
  write(
    'workloads',
    read('../../mkosi.profiles/daemon/mkosi.extra/usr/lib/canaveral-os/workloads').replaceAll(
      /(?<![\w}])\/(?=(?:usr|var|run)\/)/g,
      `${dir}/`,
    ),
  );
  const settings = join(dir, 'run/canaveral-os/workloads.env');
  write(
    'usr/lib/canaveral-os/runtimes',
    `#!/bin/sh\n[ -e ${settings} ] && [ ! -e ${dir}/full ] && echo "$*$(cut -d ' ' -f 1 ${dir}/started 2>/dev/null)" >> ${dir}/rechecks\n`,
    0o755,
  );
  write('bin/systemctl', `#!/bin/sh\necho "$*" >> ${dir}/started\n[ ! -e ${dir}/broken ]\n`, 0o755);
  const member = 'var/lib/canaveral-core/node-enrolment.json';
  const run = () => {
    rmSync(join(dir, 'started'), { force: true });
    const { status, stderr } = spawnSync('sh', [join(dir, 'workloads')], {
      encoding: 'utf8',
      env: { PATH: `${join(dir, 'bin')}:${process.env.PATH}` },
    });
    assert.equal(status, 0, stderr);
    const started = existsSync(join(dir, 'started'));
    assert.equal(existsSync(settings), started || existsSync(join(dir, 'full')));
    return started && readFileSync(join(dir, 'started'), 'utf8');
  };
  mkdirSync(join(dir, 'usr/lib/canaveral-runtimes'), { recursive: true });
  assert.equal(run(), false);
  // A join that did not end leaves this file too.
  write(member, '{"state": "pending"}');
  assert.equal(run(), false);
  write(member, '{\n  "state": "active"\n}');
  // Nothing runs work while the runtimes cannot be kept from it.
  write('full');
  assert.equal(run(), false);
  rmSync(join(dir, 'full'));
  // One that ended before it asked for the check does so at its next start.
  write('broken');
  assert.doesNotMatch(run(), /retry/);
  rmSync(join(dir, 'broken'));
  rmSync(join(dir, 'rechecks'));
  const [started, again] = run().trimEnd().split('\n');
  assert.match(started, /^start --no-block /);
  assert.deepEqual(
    started.match(/canaveral-\S+\.service/g).toSorted(),
    workers.map((name) => `canaveral-${name}.service`).toSorted(),
  );
  assert.equal(again, 'restart --no-block canaveral-os-runtimes-retry.service');
  // The runtimes are off before anything starts, and again when all of it is on its
  // way, for a check of the machine that began in between. Only when this is new. A
  // check of the machine that starts at that moment has the settings.
  assert.equal(readFileSync(join(dir, 'rechecks'), 'utf8'), '--recheck\n--recheckstart\n');
  assert.doesNotMatch(run(), /retry/);
  assert.equal(readFileSync(join(dir, 'rechecks'), 'utf8'), '--recheck\n--recheckstart\n');
  // canaverald starts without them, so that the cluster hears about it.
  write('broken');
  assert.ok(run());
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
  rmSync(join(dir, 'usr/lib/canaveral-runtimes'), { recursive: true });
  assert.equal(run(), false);
});
