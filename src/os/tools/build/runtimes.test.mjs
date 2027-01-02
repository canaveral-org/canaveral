import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  readlinkSync,
  realpathSync,
  rmSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const source = (path) => fileURLToPath(new URL(`../../${path}`, import.meta.url));
const sum = (text) => createHash('sha256').update(text).digest('hex');
// The shell of the image, where the computer has it.
const shell = ['/bin/dash', '/usr/bin/dash'].find(existsSync) ?? 'sh';
const KEY = 'AAAABBBBCCCCDDDD';
const PRINT = `111122223333444455556666${KEY}`;
const good = [
  `NEWSIG`,
  `GOODSIG ${KEY} dev`,
  `VALIDSIG ${PRINT} 2026-12-30 0 0 4 0 22 8 00 ${PRINT}`,
];

// Runs the script of the image in a folder, with stand-ins for the programs that
// download, check signatures, look into an image and start services.
function machine(t) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'runtimes-test-')));
  const store = join(dir, 'var/lib/canaveral-os/runtimes');
  // A disk that the machine cannot write to. Root can always write to these.
  const writable = (on) => {
    if (!existsSync(store)) {
      return;
    }
    for (const path of ['.', ...readdirSync(store, { recursive: true })]) {
      if (lstatSync(join(store, path)).isSymbolicLink()) {
        continue;
      }
      const folder = lstatSync(join(store, path)).isDirectory();
      chmodSync(join(store, path), (on ? 0o600 : 0o400) | (folder ? 0o100 : 0));
    }
  };
  t.after(() => {
    writable(true);
    rmSync(dir, { recursive: true, force: true });
  });
  const write = (name, data = '', mode = 0o644) => {
    const path = join(dir, name);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, data, { mode });
  };
  const read = (name) => readFileSync(join(dir, name), 'utf8');
  for (const name of ['runtimes', 'request-restart']) {
    write(
      `usr/lib/canaveral-os/${name}`,
      `#!${shell}\n${readFileSync(
        source(`mkosi.extra/usr/lib/canaveral-os/${name}`),
        'utf8',
      ).replaceAll(/(?<![\w}])\/(?=(?:usr|var|run|efi|proc)\/)/g, `${dir}/`)}`,
      0o755,
    );
  }
  // One that is in /usr already has the same files as the system.
  write(
    'usr/lib/canaveral-os/runtime-image',
    `#!/bin/sh\n[ "$(cat "$4")" = "$1 $2 $3" ] && { [ "$6" = later ] || [ ! -e "${dir}/merged-$1" ]; }\n`,
    0o755,
  );
  write('usr/lib/canaveral-os/tracks/dev/folder', 'dev-1\n');
  write('usr/lib/canaveral-os/update-source', 'http://lab\n');
  write(
    'usr/lib/systemd/systemd-pull',
    `#!/bin/sh\necho "\${4##*/}" >> ${dir}/asked\n[ ! -e ${dir}/swap ] || sh ${dir}/swap\ncat "${dir}/server/\${4##*/}"\n`,
    0o755,
  );
  mkdirSync(join(dir, 'run'));
  write('proc/cmdline', 'ro\n');
  write('var/lib/canaveral-os/update.conf', 'track=dev\n');
  // A signature here is the checksum of its list, and then what gpg says about it.
  write(
    'bin/gpg',
    `#!/bin/sh
for last; do before=$list; list=$last; done
[ "$(sed -n 1p "$before")" = "$(sha256sum < "$list" | cut -d ' ' -f 1)" ] || exit 1
sed '1d; s/^/[GNUPG:] /' "$before"
[ ! -e ${dir}/after-check ] || sh ${dir}/after-check
`,
    0o755,
  );
  write('bin/flock', '#!/bin/sh\n', 0o755);
  // Fails while "sync-fails" is there, or from the moment that a command in it says.
  write('bin/sync', `#!/bin/sh\n[ ! -e ${dir}/sync-fails ] || ! sh ${dir}/sync-fails\n`, 0o755);
  // The room in /run: free bytes, and the inodes in all and free.
  write(
    'bin/findmnt',
    `#!/bin/sh\ncat "${dir}/room" 2>/dev/null || echo 99999999 800000 790000\n`,
    0o755,
  );
  write('bin/uname', '#!/bin/sh\necho x86_64\n', 0o755);
  write('bin/timeout', '#!/bin/sh\n[ "$1" != -k ] || shift 2\nshift\nexec "$@"\n', 0o755);
  write(
    'bin/systemctl',
    // A file says what became of a service: failed, stopped, or done when it runs once.
    `#!/bin/sh
for unit; do :; done
case "$1 $2" in
  'show -p')
    [ ! -e "${dir}/looks-$unit" ] || sh "${dir}/looks-$unit"
    cat "${dir}/state-$unit" 2>/dev/null || echo ActiveState=active Type=simple ;;
  '-q '*) exit 1 ;;
  'daemon-reload '*) [ ! -e "${dir}/no-reload" ] ;;
  *) echo "$*" >> ${dir}/asked-systemd
    [ "$1" != stop ] || [ ! -e "${dir}/stops-$unit" ] || sh "${dir}/stops-$unit" ;;
esac
`,
    0o755,
  );
  if (process.platform === 'darwin') {
    write(
      'bin/mv',
      '#!/bin/sh\n[ "$1" != -Tf ] || { shift; set -- -hf "$@"; }\nexec /bin/mv "$@"\n',
      0o755,
    );
  }

  const name = (version, id, type) => `canaveral-dev_${version}.runtime-${id}-x86-64.${type}`;
  // Every release here has the ids that it names, and each has a file.
  const publish = (releases, { says = good, expires = '2999-01-01' } = {}) => {
    let list = `${sum('')}  expires-${expires}\n`;
    for (const [version, ids] of Object.entries(releases)) {
      for (const id of ids) {
        for (const [type, text] of [
          ['raw', `${id} ${version} x86-64\n`],
          ['json', `{"id":"${id}"}\n`],
        ]) {
          write(`server/${name(version, id, type)}`, text);
          list += `${sum(text)}  ${name(version, id, type)}\n`;
        }
      }
    }
    write('server/SHA256SUMS', list);
    write('server/SHA256SUMS.gpg', [sum(list), ...says, ''].join('\n'));
  };
  const choose = (...ids) =>
    write('var/lib/canaveral-os/runtimes.conf', ids.map((id) => `${id}\n`).join(''));
  const run = (version, ...args) => {
    write('usr/lib/os-release', `IMAGE_VERSION=${version}\n`);
    if (!existsSync(join(dir, `efi/EFI/Linux/canaveral_${version}.efi`))) {
      write(`efi/EFI/Linux/canaveral_${version}.efi`);
    }
    return spawnSync(shell, [join(dir, 'usr/lib/canaveral-os/runtimes'), ...args], {
      cwd: dir,
      encoding: 'utf8',
      env: { PATH: `${join(dir, 'bin')}:${process.env.PATH}` },
    });
  };
  const states = () =>
    Object.fromEntries(
      JSON.parse(read('run/canaveral-os/runtimes.json')).runtimes.map(({ id, state, reason }) => [
        id,
        reason ?? state,
      ]),
    );
  // The first half of a start, and what systemd-sysext then makes of it.
  const start = (version) => {
    for (const path of [
      'run',
      'usr/lib/extension-release.d',
      'usr/lib/canaveral-runtimes',
      'asked-systemd',
    ]) {
      rmSync(join(dir, path), { recursive: true, force: true });
    }
    mkdirSync(join(dir, 'run/extensions'), { recursive: true });
    mkdirSync(join(dir, 'run/canaveral-os'));
    const { status, stderr } = run(version, '--prepare');
    assert.equal(status, 0, stderr);
    const offered = readdirSync(join(dir, 'run/extensions')).map((file) =>
      file.slice('canaveral-runtime-'.length, -'.raw'.length),
    );
    for (const id of offered) {
      write(`usr/lib/extension-release.d/extension-release.canaveral-runtime-${id}`);
      write(
        `usr/lib/canaveral-runtimes/${id}/check`,
        `#!/bin/sh\n[ ! -e ${dir}/breaks-${id}-${version} ]\n`,
        0o755,
      );
    }
    return offered.toSorted();
  };
  // Give ID a service, and say what a command has to do to end it.
  const service = (id) => {
    const unit = `canaveral-runtime-${id}.service`;
    write(`usr/lib/systemd/system/${unit}`);
    return (state, type = 'simple', condition = 'yes') =>
      `printf '%s\\n' ActiveState=${state} ConditionResult=${condition} Result=${state === 'failed' ? 'exit-code' : 'success'} RemainAfterExit=no Type=${type} > ${dir}/state-${unit}\n`;
  };
  const health = (version, when = 'working') => run(version, '--health', when).status;
  const boot = (version, when) => ({
    offered: start(version),
    result: health(version, when),
    states: states(),
  });
  const set = (version, link) => {
    try {
      return join(store, version, readlinkSync(join(store, version, link)));
    } catch {
      return null;
    }
  };
  const fetch = (version) => {
    const { status, stderr } = run(version);
    assert.equal(status, 0, stderr);
  };
  return {
    dir,
    store,
    write,
    read,
    publish,
    choose,
    run,
    fetch,
    start,
    health,
    service,
    boot,
    states,
    set,
    name,
    writable,
  };
}
const breaks = (box, id, version) => box.write(`breaks-${id}-${version}`);

test('a chosen runtime starts at the next start, and the last one goes without the server', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  assert.deepEqual(box.states(), { a: 'chosen', b: 'available' });
  assert.deepEqual(box.boot('1'), {
    offered: ['a'],
    result: 0,
    states: { a: 'active', b: 'available' },
  });
  assert.equal(box.set('1', 'good'), box.set('1', 'next'));
  rmSync(join(box.dir, 'server'), { recursive: true });
  rmSync(join(box.dir, 'var/lib/canaveral-os/runtimes.conf'));
  box.fetch('1');
  assert.deepEqual(box.boot('1'), {
    offered: [],
    result: 0,
    states: { a: 'available', b: 'available' },
  });
});

test('only a good signature of a key that still counts makes a list count', (t) => {
  const box = machine(t);
  box.choose('a');
  const valid = good[2];
  for (const says of [
    [],
    [good[0], good[1]],
    [good[0], valid],
    [good[0], `EXPKEYSIG ${KEY} dev`, valid],
    [good[0], `REVKEYSIG ${KEY} dev`, valid],
    [good[0], `EXPSIG ${KEY} dev`, valid],
    [good[0], good[1], good[0], valid],
    [good[0], 'GOODSIG 0000111122223333 dev', valid],
    [good[0], good[1], `REVKEYSIG ${KEY} dev`, valid],
    [good[0], good[1], 'VALIDSIG'],
  ]) {
    box.publish({ 1: ['a'] }, { says });
    const { status, stderr } = box.run('1');
    assert.equal(status, 1, says.join());
    assert.match(stderr, /Nobody who may publish/);
    assert.equal(box.set('1', 'next'), null);
  }
  // And at the start, for a list that was good when it came.
  box.publish({ 1: ['a'] });
  box.fetch('1');
  box.write(
    join(box.set('1', 'next').slice(box.dir.length + 1), 'SHA256SUMS.gpg'),
    [
      sum(readFileSync(join(box.set('1', 'next'), 'SHA256SUMS'))),
      good[0],
      `REVKEYSIG ${KEY} dev`,
      valid,
      '',
    ].join('\n'),
  );
  assert.deepEqual(box.start('1'), []);
});

test('a list that changes after its signature was checked is not read again', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'] });
  box.choose('a');
  box.fetch('1');
  const set = box.set('1', 'next');
  const file = box.name('1', 'a', 'raw');
  const other = 'a 1 x86-64\n\n';
  // Put another file there, with a list that has its checksum, right after the check.
  box.write(
    'after-check',
    `cd "${set}" && printf '${other.replaceAll('\n', '\\n')}' > other && mv other ${file} && echo "${sum(other)}  ${file}" > SHA256SUMS\n`,
  );
  assert.deepEqual(box.start('1'), []);
  assert.equal(readFileSync(join(set, 'SHA256SUMS'), 'utf8'), `${sum(other)}  ${file}\n`);
});

test(
  'a machine that cannot write leaves a new runtime out and never asks for a restart',
  { skip: process.getuid() === 0 },
  (t) => {
    const box = machine(t);
    box.publish({ 1: ['a', 'b'] });
    box.choose('a');
    box.fetch('1');
    box.boot('1');
    box.choose('a', 'b');
    box.fetch('1');
    breaks(box, 'b', '1');
    // It can write at the start, and no longer when b does not work.
    assert.deepEqual(box.start('1'), ['a', 'b']);
    box.writable(false);
    assert.equal(box.health('1'), 0);
    assert.match(box.states().b, /check failed/);
    for (let time = 0; time < 4; time++) {
      const { offered, result, states } = box.boot('1');
      assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
      assert.match(states.b, /cannot write to its disk/);
    }
    box.writable(true);
    assert.deepEqual([box.boot('1').result, box.boot('1').offered], [10, ['a']]);
  },
);

test('a new runtime that stops the machine is left out at the third start', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.choose('a', 'b');
  box.fetch('1');
  assert.deepEqual(
    [box.start('1'), box.start('1')],
    [
      ['a', 'b'],
      ['a', 'b'],
    ],
  );
  // Release 2, which waits, then goes without it from its first start.
  for (const version of ['1', '2']) {
    const { offered, result, states } = box.boot(version, 'trial');
    assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
    assert.match(states.b, /set aside/);
  }
});

test('a release on trial only goes for a runtime that worked before', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  // Release 2 waits when somebody chooses b, which works on neither.
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.choose('a', 'b');
  box.fetch('1');
  breaks(box, 'b', '2');
  assert.equal(box.boot('2', 'trial').result, 10);
  let next = box.boot('2');
  assert.deepEqual([next.offered, next.result, next.states.a], [['a'], 0, 'active']);
  // Going back to 1, which has a good set and the new choice, and does not try b.
  breaks(box, 'b', '1');
  next = box.boot('1', 'trial');
  assert.deepEqual([next.offered, next.result], [['a'], 0]);
  // Whoever goes back needs this release, also without the one that worked.
  breaks(box, 'a', '1');
  const back = box.boot('1', 'trial');
  assert.deepEqual([back.result, back.states.a], [0, 'Its check failed.']);
  // On a newer one it does count.
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
});

test('what a stopped download left goes before the next one, and what a release still needs stays', (t) => {
  const box = machine(t);
  box.publish({ 2: ['a'], 3: ['a'] });
  box.choose('a');
  box.fetch('2');
  box.boot('2');
  for (const name of ['0/set.x/file', '1/set.x/file', '2/set.x/file', '3/set.x/file']) {
    box.write(`var/lib/canaveral-os/runtimes/${name}`);
  }
  box.write('efi/EFI/Linux/canaveral_1.efi');
  const { status, stdout } = box.run('2', '--stage', '3');
  assert.equal(status, 0, stdout);
  assert.deepEqual(readdirSync(box.store).toSorted(), ['1', '2', '3']);
  for (const version of ['2', '3']) {
    assert.equal(
      readdirSync(join(box.store, version)).filter((name) => name.startsWith('set.')).length,
      1,
    );
  }
  // Without its boot files, this machine cannot tell which releases it has.
  rmSync(join(box.dir, 'efi'), { recursive: true });
  mkdirSync(join(box.dir, 'efi'));
  const { status: again } = spawnSync(
    shell,
    [join(box.dir, 'usr/lib/canaveral-os/runtimes'), '--stage', '3'],
    { cwd: box.dir, env: { PATH: `${join(box.dir, 'bin')}:${process.env.PATH}` } },
  );
  assert.equal(again, 0);
  assert.deepEqual(readdirSync(box.store).toSorted(), ['1', '2', '3']);
});

test('a runtime that was set aside stays aside on the next release, until somebody chooses again', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  breaks(box, 'b', '1');
  // What uses a runtime without a service of its own learns which ones work.
  const ready = () => box.read('run/canaveral-os/runtimes/ready');
  assert.equal(box.boot('1').result, 10);
  assert.equal(ready(), 'a\n');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  assert.deepEqual(box.boot('2', 'trial').offered, ['a']);
  assert.equal(ready(), 'a\n');
  box.fetch('2');
  assert.deepEqual(box.boot('2').offered, ['a', 'b']);
});

test('a runtime that is no longer chosen does not start, also before a download', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  box.boot('1');
  const before = box.set('1', 'good');
  box.choose('a');
  assert.deepEqual(box.boot('1'), {
    offered: ['a'],
    result: 0,
    states: { a: 'active', b: 'available' },
  });
  assert.match(box.read('asked-systemd'), /start --no-block canaveral-os-runtimes.service/);
  assert.equal(box.set('1', 'good'), before);
  // A file that nobody can read takes nothing away.
  box.choose('a', 'b', 'NOT AN ID');
  assert.deepEqual(box.boot('1').offered, ['a', 'b']);
  const file = join(box.dir, 'var/lib/canaveral-os/runtimes.conf');
  rmSync(file);
  mkdirSync(file);
  assert.deepEqual(box.boot('1').offered, ['a', 'b']);
});

test('a release on trial goes when its set is gone and a runtime worked before', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.fetch('1');
  rmSync(join(box.store, '2'), { recursive: true });
  assert.equal(box.boot('2', 'trial').result, 1);
  // One that never worked is no reason to go.
  box.choose('b');
  assert.equal(box.boot('2', 'trial').result, 0);
});

test('a release on trial goes when it lacks a chosen runtime that worked before', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  box.boot('1');
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  // Nothing of b came for 2, and it is not a part of what 1 has now.
  assert.equal(box.boot('2', 'trial').result, 0);
  box.fetch('1');
  box.boot('1');
  rmSync(join(box.store, '2'), { recursive: true });
  box.choose('a');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  box.choose('a', 'b');
  const { result, states } = box.boot('2', 'trial');
  assert.equal(result, 1);
  assert.match(states.b, /works on an earlier release/);
});

test('going back to an older release does not depend on what a newer one has', (t) => {
  const box = machine(t);
  box.publish({ 9: ['a', 'b'], 10: ['a', 'b'] });
  box.choose('a');
  box.fetch('9');
  box.boot('9');
  box.choose('a', 'b');
  box.fetch('10');
  assert.equal(box.boot('10').states.b, 'active');
  const { offered, result } = box.boot('9', 'trial');
  assert.deepEqual([offered, result], [['a'], 0]);
  rmSync(join(box.store, '9'), { recursive: true });
  assert.equal(box.boot('9', 'trial').result, 0);
});

test('a release that waits has to work with what worked since', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.choose('a');
  box.fetch('1');
  assert.equal(readFileSync(join(box.set('2', 'next'), 'untested'), 'utf8'), 'a\n');
  box.boot('1');
  assert.equal(readFileSync(join(box.set('2', 'next'), 'untested'), 'utf8'), '');
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
});

test('a release that a working runtime stops goes, also when the power failed before it knew', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  writeFileSync(join(box.set('2', 'next'), 'untested'), 'a\n');
  assert.deepEqual([box.start('2'), box.start('2')], [['a'], ['a']]);
  const { offered, result } = box.boot('2', 'trial');
  assert.deepEqual([offered, result], [[], 1]);
  assert.deepEqual(box.boot('1').offered, ['a']);
});

test('only someone who chooses again brings back what was set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'], 3: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  box.fetch('2');
  breaks(box, 'b', '2');
  assert.equal(box.boot('2').result, 10);
  // Back on 1, whose set has no b, the check of the start fetches it.
  box.boot('1', 'trial');
  assert.match(box.read('asked-systemd'), /canaveral-os-runtimes.service/);
  box.fetch('1');
  assert.deepEqual(box.boot('1').offered, ['a']);
  // An update to a release without it does not wait for it either.
  assert.equal(box.run('1', '--stage', '3').status, 0);
  const { offered, result } = box.boot('3', 'trial');
  assert.deepEqual([offered, result], [['a'], 0]);
  box.start('1');
  box.fetch('1');
  assert.deepEqual(box.boot('1').offered, ['a', 'b']);
});

test('a runtime that works counts, whatever happens to another one', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'], 3: ['a'] });
  box.choose('a', 'b');
  box.fetch('1');
  box.write(
    `${join(box.set('1', 'next')).slice(box.dir.length + 1)}/${box.name('1', 'b', 'raw')}`,
    'bad',
  );
  const first = box.boot('1');
  assert.deepEqual([first.offered, first.states.a], [['a'], 'active']);
  assert.match(first.states.b, /damaged/);
  // The next start and the next release go without b, and it stays chosen.
  const second = box.boot('1');
  assert.deepEqual([second.offered, second.result], [['a'], 0]);
  assert.match(second.states.b, /set aside/);
  assert.equal(box.run('1', '--stage', '3').status, 0);
  assert.equal(box.run('1', '--stage', '2').status, 0);
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
});

test('a fetch by the machine itself asks for no restart that changes nothing', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  breaks(box, 'b', '1');
  assert.equal(box.boot('1').result, 10);
  box.boot('1');
  box.write('run/canaveral-os/runtimes/by-itself');
  const { status, stderr } = box.run('1');
  assert.deepEqual([status, /nothing has to change/.test(stderr)], [0, true]);
  assert.match(box.states().b, /set aside/);
  // A fetch that fails for another one changes nothing for it.
  box.choose('a', 'b', 'c');
  assert.equal(box.run('1').status, 1);
  assert.match(box.states().b, /set aside/);
  assert.match(box.states().c, /has no runtime/);
});

test('a choice that cannot be read any more during the download changes nothing', (t) => {
  const box = machine(t);
  const file = join(box.dir, 'var/lib/canaveral-os/runtimes.conf');
  box.publish({ 1: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  const before = box.set('1', 'next');
  rmSync(file);
  box.publish({ 1: ['a', 'b'] });
  box.write('swap', `mkdir -p ${file}\n`);
  rmSync(join(before, 'SHA256SUMS'));
  assert.equal(box.run('1').status, 1);
  assert.equal(box.set('1', 'next'), before);
});

test('only the runtime that stopped the machine is set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b', 'c'] });
  box.choose('a', 'b', 'c');
  box.fetch('1');
  // The machine stops in the check of b, after a worked and before c began.
  for (let time = 0; time < 2; time++) {
    assert.deepEqual(box.start('1'), ['a', 'b', 'c']);
    const check = 'usr/lib/canaveral-runtimes/b/check';
    box.write(check, '#!/bin/sh\nkill -9 "$PPID"\n', 0o755);
    box.run('1', '--health', 'working');
  }
  let { offered, result, states } = box.boot('1');
  assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
  assert.match(states.b, /set aside/);
  assert.match(states.c, /tried at the next restart/);
  ({ offered, result, states } = box.boot('1'));
  assert.deepEqual([offered, result, states.c], [['a', 'c'], 0, 'active']);
  assert.match(states.b, /set aside/);
  assert.equal(box.set('1', 'good'), box.set('1', 'next'));
});

test('another release that waits does not try a runtime that was set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.choose('a', 'b');
  box.fetch('1');
  breaks(box, 'b', '1');
  assert.equal(box.boot('1').result, 10);
  const { offered, result, states } = box.boot('2', 'trial');
  assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
  assert.match(states.b, /set aside/);
  // Whoever chooses again tries it again, on both.
  box.fetch('1');
  assert.deepEqual(
    [box.start('1'), box.start('2')],
    [
      ['a', 'b'],
      ['a', 'b'],
    ],
  );
});

test('going back tries a runtime that never worked on the older release', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.fetch('2');
  assert.deepEqual(box.boot('2').states, { a: 'active' });
  assert.equal(box.run('2', '--stage', '1').status, 0);
  // It stops the older release each time, before anything checks it.
  assert.deepEqual([box.start('1'), box.start('1'), box.start('1')], [['a'], ['a'], []]);
  assert.equal(box.health('1', 'trial'), 0);
  // It still works on the newer one.
  assert.deepEqual(box.boot('2').states, { a: 'active' });
});

test('a new runtime whose list is damaged holds up no update', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: [] });
  box.choose('a');
  box.fetch('1');
  rmSync(join(box.set('1', 'next'), 'SHA256SUMS.gpg'));
  assert.match(box.boot('1').states.a, /list is damaged/);
  assert.equal(box.run('1', '--stage', '2').status, 0);
});

test('a fetch that fails keeps the reason of what was set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  box.write('breaks-a-1');
  box.boot('1');
  const { a } = box.states();
  rmSync(join(box.dir, 'server/SHA256SUMS'));
  rmSync(box.set('1', 'next'), { recursive: true });
  box.write('run/canaveral-os/runtimes/by-itself');
  assert.equal(box.run('1').status, 1);
  assert.equal(box.states().a, a);
});

test('a runtime that nobody needs holds up nothing when its description is missing', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  rmSync(join(box.dir, 'server', box.name('1', 'b', 'json')));
  box.fetch('1');
  assert.deepEqual(box.boot('1').states, { a: 'active' });
  // It does when somebody chooses it.
  box.choose('a', 'b');
  assert.equal(box.run('1').status, 1);
  assert.match(box.states().b, /description/);
});

test('a runtime can go without the server when the description of another one never came', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  rmSync(join(box.dir, 'server', box.name('1', 'b', 'json')));
  box.fetch('1');
  box.boot('1');
  rmSync(join(box.dir, 'server'), { recursive: true });
  box.choose();
  box.fetch('1');
  assert.match(box.read('asked-systemd'), /reboot/);
  assert.deepEqual(box.boot('1').offered, []);
});

// The check of ID fails while OTHER is there too.
const clashes = (box, id, other) => {
  const file = join(box.dir, 'usr/lib/extension-release.d');
  const path = `${file}/extension-release.canaveral-runtime-${other}`;
  const check = join(box.dir, `usr/lib/canaveral-runtimes/${id}/check`);
  writeFileSync(check, `#!/bin/sh\n[ ! -e ${path} ]\n`);
};

test('a runtime that worked before gets no work until it passes again, without a restart', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  assert.deepEqual(box.boot('1').states, { a: 'active', b: 'active' });
  const state = (name) => {
    const file = join(box.dir, 'run/canaveral-os/runtimes', name);
    return existsSync(file) ? readFileSync(file, 'utf8').trim() : '';
  };
  const asks = () =>
    existsSync(join(box.dir, 'asked-systemd')) &&
    /start .*runtimes-retry/.test(box.read('asked-systemd'));
  assert.ok(!asks());
  breaks(box, 'b', '1');
  const { offered, result, states } = box.boot('1');
  assert.deepEqual([offered, result], [['a', 'b'], 0]);
  assert.deepEqual(states, { a: 'active', b: 'Its check failed.' });
  assert.deepEqual([state('ready'), state('active'), asks()], ['a', 'a', true]);
  // It stays like that while the check fails.
  assert.equal(box.run('1', '--retry').status, 1);
  assert.deepEqual([state('ready'), box.states().b], ['a', 'Its check failed.']);
  rmSync(join(box.dir, 'breaks-b-1'));
  assert.equal(box.run('1', '--retry').status, 0);
  assert.deepEqual([state('ready'), state('active')], ['a\nb', 'a\nb']);
  assert.deepEqual(box.states(), { a: 'active', b: 'active' });
  // Also when /run was too full at the start to note what that selected.
  rmSync(join(box.dir, 'run/canaveral-os/runtimes/selected'));
  assert.equal(box.run('1', '--recheck').status, 0);
  assert.equal(box.run('1', '--retry').status, 0);
  assert.equal(state('ready'), 'a\nb');
  // Nothing is left to do then, and another look at the machine finds the same.
  assert.equal(box.run('1', '--retry').status, 0);
  assert.equal(box.health('1'), 0);
  assert.equal(state('ready'), 'a\nb');
});

test('a runtime passes its check once more when that looks at more than before', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b', 'c'] });
  box.choose('a', 'b', 'c');
  box.fetch('1');
  // One is set aside, and nothing brings it back in this start.
  breaks(box, 'c', '1');
  assert.equal(box.boot('1').result, 10);
  rmSync(join(box.dir, 'breaks-c-1'));
  const lines = (name) => box.read(`run/canaveral-os/runtimes/${name}`).split('\n').filter(Boolean);
  const open = () => existsSync(join(box.dir, 'run/canaveral-os/runtimes/ready'));
  assert.ok(open());
  assert.equal(box.run('1', '--recheck').status, 0);
  assert.ok(!open());
  breaks(box, 'b', '1');
  assert.equal(box.run('1', '--retry').status, 1);
  assert.deepEqual([lines('ready'), lines('active')], [['a'], ['a']]);
  assert.deepEqual([box.states().a, box.states().b], ['active', 'Its check failed.']);
  rmSync(join(box.dir, 'breaks-b-1'));
  assert.equal(box.run('1', '--retry').status, 0);
  assert.deepEqual(
    [lines('ready'), lines('active').toSorted()],
    [
      ['a', 'b'],
      ['a', 'b'],
    ],
  );
  // Before the check of the machine this asks for nothing that it does not do.
  box.start('1');
  assert.equal(box.run('1', '--recheck').status, 0);
  box.health('1');
  assert.equal(box.run('1', '--retry').status, 0);
  assert.deepEqual(lines('ready'), ['a', 'b']);
});

test('a runtime gets no work while the machine is checked', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  const lines = (name) => {
    const file = join(box.dir, 'run/canaveral-os/runtimes', name);
    return existsSync(file) ? readFileSync(file, 'utf8').split('\n').filter(Boolean) : [];
  };
  box.start('1');
  const check = join(box.dir, 'usr/lib/canaveral-runtimes/b/check');
  const was = readFileSync(check, 'utf8');
  const seen = join(box.dir, 'seen');
  const look = `[ -e ${box.dir}/run/canaveral-os/runtimes/ready ] && echo open >${seen} || echo closed >${seen}\n`;
  const during = (more) => {
    writeFileSync(check, `#!/bin/sh\n${look}${more}`);
    box.health('1');
    return readFileSync(seen, 'utf8');
  };
  // Without the file all of them are off.
  assert.equal(during(''), 'closed\n');
  assert.deepEqual(lines('ready'), ['a', 'b']);
  // One that failed stays off while the machine is checked again.
  during('exit 1\n');
  assert.deepEqual(lines('ready'), ['a']);
  assert.equal(during('exit 1\n'), 'closed\n');
  assert.deepEqual(lines('ready'), ['a']);
  // What runs work can come while it is tried again, and then that does not count.
  const script = join(box.dir, 'usr/lib/canaveral-os/runtimes');
  writeFileSync(check, `#!/bin/sh\nsh ${script} --recheck\n`);
  assert.equal(box.run('1', '--retry').status, 1);
  assert.deepEqual(lines('ready'), []);
  // Nor does a try that another check of the machine overtakes.
  writeFileSync(check, '#!/bin/sh\n');
  writeFileSync(
    join(box.dir, 'usr/lib/canaveral-runtimes/a/check'),
    `#!/bin/sh\nrm -f ${box.dir}/run/canaveral-os/runtimes/trying\n`,
  );
  assert.equal(box.run('1', '--retry').status, 1);
  assert.deepEqual(lines('ready'), []);
  // The next one tries all that did not pass, also when nobody could note it.
  writeFileSync(join(box.dir, 'usr/lib/canaveral-runtimes/a/check'), '#!/bin/sh\n');
  writeFileSync(check, was);
  assert.equal(box.run('1', '--retry').status, 0);
  assert.deepEqual(lines('ready'), ['a', 'b']);
});

test('a check of the machine starts again when what runs work came meanwhile', (t) => {
  for (const [first, then, result, trial, worked] of [
    // Its services were only starting.
    ['exit 1', 'exit 0', 0, ['a'], true],
    ['exit 1', 'exit 0', 0, ['a'], false],
    // It passed without them, and does not work with them.
    ['exit 0', 'exit 1', 1, [], true],
    ['exit 0', 'exit 1', 10, [], false],
  ]) {
    const box = machine(t);
    box.publish({ 1: ['a'], 2: ['a'] });
    box.choose('a');
    box.fetch('1');
    if (worked) {
      assert.equal(box.boot('1').result, 0);
    }
    assert.equal(box.run('1', '--stage', '2').status, 0);
    box.start('2');
    const check = join(box.dir, 'usr/lib/canaveral-runtimes/a/check');
    const script = join(box.dir, 'usr/lib/canaveral-os/runtimes');
    const waited = join(box.dir, 'waited');
    writeFileSync(
      join(box.dir, 'usr/lib/canaveral-os/workloads'),
      `#!/bin/sh\necho "$*" >>${waited}\n`,
      { mode: 0o755 },
    );
    writeFileSync(
      check,
      `#!/bin/sh\n[ ! -e ${waited} ] || ${then}\nsh ${script} --recheck\n${first}\n`,
    );
    assert.equal(box.health('2', 'trial'), result);
    assert.equal(readFileSync(waited, 'utf8'), '--wait\n');
    const live = join(box.dir, 'run/canaveral-os/runtimes');
    assert.deepEqual(readFileSync(join(live, 'active'), 'utf8').split('\n').filter(Boolean), trial);
    // A release that goes back never lets work in.
    assert.equal(existsSync(join(live, 'ready')), result !== 1);
  }
});

test('a check of the machine waits for what runs work when that came just before', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.start('1');
  const waited = join(box.dir, 'waited');
  writeFileSync(
    join(box.dir, 'usr/lib/canaveral-os/workloads'),
    `#!/bin/sh\necho "$*" >>${waited}\n`,
    { mode: 0o755 },
  );
  writeFileSync(
    join(box.dir, 'usr/lib/canaveral-runtimes/a/check'),
    `#!/bin/sh\n[ -e ${waited} ]\n`,
  );
  assert.equal(box.run('1', '--recheck').status, 0);
  assert.equal(box.health('1'), 0);
  assert.deepEqual(box.states(), { a: 'active' });
  assert.equal(readFileSync(waited, 'utf8'), '--wait\n');
});

test('a retry that an update holds up says nothing', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  assert.equal(box.run('1', '--recheck').status, 0);
  const flock = join(box.dir, 'bin/flock');
  writeFileSync(flock, '#!/bin/sh\n[ "$1" != -n ]\n', { mode: 0o755 });
  const problems = () => box.read('run/canaveral-os/runtimes/problems');
  breaks(box, 'a', '1');
  assert.equal(box.run('1', '--retry').status, 1);
  assert.equal(problems(), '');
  rmSync(join(box.dir, 'breaks-a-1'));
  assert.equal(box.run('1', '--retry').status, 1);
  assert.ok(!existsSync(join(box.dir, 'run/canaveral-os/runtimes/ready')));
  writeFileSync(flock, '#!/bin/sh\n', { mode: 0o755 });
  assert.equal(box.run('1', '--retry').status, 0);
  assert.equal(box.read('run/canaveral-os/runtimes/ready'), 'a\n');
});

test('a runtime gets no work before the disk has the note that it works', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.start('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  box.write('sync-fails');
  box.health('1');
  assert.equal(box.read('run/canaveral-os/runtimes/ready'), '');
  assert.match(box.read('asked-systemd'), /start .*runtimes-retry/);
  rmSync(join(box.dir, 'sync-fails'));
  assert.equal(box.run('1', '--retry').status, 0);
  assert.equal(box.read('run/canaveral-os/runtimes/ready'), 'a\n');
  // So a release that breaks it goes back.
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
});

test('a runtime that a retry brought back counts for the next release', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.service('a');
  box.write('no-reload');
  assert.equal(box.boot('1').result, 11);
  rmSync(join(box.dir, 'no-reload'));
  assert.equal(box.run('1', '--stage', '2').status, 0);
  // Without that note it waits.
  box.write('sync-fails');
  assert.equal(box.run('1', '--retry').status, 1);
  assert.ok(!existsSync(join(box.dir, 'run/canaveral-os/runtimes/ready')));
  rmSync(join(box.dir, 'sync-fails'));
  assert.equal(box.run('1', '--retry').status, 0);
  assert.equal(box.read('run/canaveral-os/runtimes/ready'), 'a\n');
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
});

test('a runtime that is set aside stays off while the machine waits for its restart', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  breaks(box, 'b', '1');
  const first = box.boot('1');
  assert.equal(first.result, 10);
  rmSync(join(box.dir, 'breaks-b-1'));
  for (let look = 0; look < 2; look++) {
    assert.equal(box.health('1'), 10);
    assert.deepEqual(box.states(), first.states);
    assert.equal(box.read('run/canaveral-os/runtimes/ready'), 'a\n');
    // Also when the machine joins its cluster before that restart.
    assert.equal(box.run('1', '--recheck').status, 0);
    assert.equal(box.run('1', '--retry').status, 0);
    assert.equal(box.read('run/canaveral-os/runtimes/ready'), 'a\n');
  }
});

test('a runtime that does not work also goes at once when nobody wants it', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  breaks(box, 'a', '1');
  box.boot('1');
  box.choose();
  box.fetch('1');
  assert.match(box.read('asked-systemd'), /reboot/);
  assert.deepEqual(box.boot('1').offered, []);
});

test('a new runtime that stops one that worked is set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('b');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  box.fetch('1');
  assert.deepEqual(box.start('1'), ['a', 'b']);
  clashes(box, 'b', 'a');
  assert.equal(box.health('1'), 10);
  assert.match(box.states().a, /Runtime b does not work together/);
  let next = box.boot('1');
  assert.deepEqual([next.offered, next.result, next.states.b], [['b'], 0, 'active']);
  // A release on trial fails, and tries again without the new one.
  box.fetch('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  assert.deepEqual(box.start('2'), ['a', 'b']);
  clashes(box, 'b', 'a');
  assert.equal(box.health('2', 'trial'), 1);
  next = box.boot('2', 'trial');
  assert.deepEqual([next.offered, next.result, next.states.b], [['b'], 0, 'active']);
});

test('a new runtime that starts after the one it stops is set aside too', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  box.fetch('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  // The check of b runs last, and only from then on a does not work.
  const late = (version, when) => {
    assert.deepEqual(box.start(version), ['a', 'b']);
    rmSync(join(box.dir, 'began'), { force: true });
    box.write(
      'usr/lib/canaveral-runtimes/a/check',
      `#!/bin/sh\n[ ! -e ${box.dir}/began ]\n`,
      0o755,
    );
    box.write('usr/lib/canaveral-runtimes/b/check', `#!/bin/sh\n: > ${box.dir}/began\n`, 0o755);
    return box.health(version, when);
  };
  assert.equal(late('2', 'trial'), 1);
  assert.deepEqual(box.boot('2', 'trial').offered, ['a']);
  box.fetch('1');
  assert.equal(late('1'), 10);
  assert.match(box.states().a, /check failed/);
  assert.match(box.states().b, /Runtime a does not work together/);
  const { offered, result, states } = box.boot('1');
  assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
});

test('a runtime that comes back next to another one has to work with it', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  for (const id of ['b', 'a']) {
    box.choose(id);
    box.fetch('1');
    assert.deepEqual(box.boot('1').offered, [id]);
  }
  box.choose('a', 'b');
  box.fetch('1');
  assert.deepEqual(box.start('1'), ['a', 'b']);
  // Neither has a check, and the service of a fails once b started.
  rmSync(join(box.dir, 'usr/lib/canaveral-runtimes/a/check'));
  const ends = box.service('a');
  box.write('usr/lib/canaveral-runtimes/b/check', `#!/bin/sh\n${ends('failed')}`, 0o755);
  assert.equal(box.health('1'), 10);
  assert.match(box.states().a, /service failed or stopped/);
  assert.match(box.states().b, /Runtime a does not work together/);
  rmSync(join(box.dir, 'state-canaveral-runtime-a.service'));
  const { offered, states } = box.boot('1');
  assert.deepEqual([offered, states.a], [['a'], 'active']);
});

test('a runtime that a failed one stopped is not shown as active', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  box.fetch('1');
  box.start('1');
  const ends = box.service('a');
  box.write('usr/lib/canaveral-runtimes/b/check', `#!/bin/sh\n${ends('failed')}exit 1\n`, 0o755);
  assert.equal(box.health('1'), 10);
  assert.match(box.states().a, /service failed or stopped/);
  rmSync(join(box.dir, 'state-canaveral-runtime-a.service'));
  assert.equal(box.boot('1').states.a, 'active');
});

test('a service that another runtime stops is not active, unless it runs once', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  const ends = box.service('a');
  const both = (...how) => {
    box.choose('a', 'b');
    box.fetch('1');
    assert.deepEqual(box.start('1'), ['a', 'b']);
    box.write('usr/lib/canaveral-runtimes/b/check', `#!/bin/sh\n${ends(...how)}`, 0o755);
    const result = box.health('1');
    rmSync(join(box.dir, 'state-canaveral-runtime-a.service'));
    return result;
  };
  assert.equal(both('inactive'), 10);
  assert.match(box.states().a, /service failed or stopped/);
  assert.equal(box.boot('1').states.a, 'active');
  // One that systemd did not start, because a condition of its unit is not met.
  assert.equal(both('inactive', 'oneshot', 'no'), 10);
  assert.equal(both('inactive', 'oneshot'), 0);
  assert.deepEqual(box.states(), { a: 'active', b: 'active' });
});

test('a runtime that another one stops never counts as one that works', (t) => {
  // The service of a fails once b started.
  const late = (box, version, when) => {
    assert.deepEqual(box.start(version), ['a', 'b']);
    const ends = box.service('a')('failed');
    box.write('usr/lib/canaveral-runtimes/b/check', `#!/bin/sh\n${ends}`, 0o755);
    const result = box.health(version, when);
    rmSync(join(box.dir, 'state-canaveral-runtime-a.service'));
    return result;
  };
  // Both are new.
  let box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  assert.equal(late(box, '1'), 10);
  assert.match(box.states().a, /service failed or stopped/);
  assert.equal(box.states().b, 'active');
  const { offered, result, states } = box.boot('1');
  assert.deepEqual([offered, result, states.b], [['b'], 0, 'active']);
  // Both worked on the release before.
  box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  box.boot('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  assert.equal(late(box, '2', 'trial'), 1);
  assert.equal(box.set('2', 'good'), null);
});

test('a runtime whose service ends during a check does not count as one that works', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  const ends = box.service('a')('failed');
  // In its own check.
  box.choose('a');
  box.fetch('1');
  box.start('1');
  box.write('usr/lib/canaveral-runtimes/a/check', `#!/bin/sh\n${ends}`, 0o755);
  assert.equal(box.health('1'), 10);
  assert.match(box.states().a, /service failed or stopped/);
  assert.ok(!existsSync(join(box.store, '1/worked')));
  rmSync(join(box.dir, 'state-canaveral-runtime-a.service'));
  // In the last check of all, which is the second one of b.
  box.choose('a', 'b');
  box.fetch('1');
  box.boot('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  box.start('2');
  const again = join(box.dir, 'again');
  box.write(
    'usr/lib/canaveral-runtimes/b/check',
    `#!/bin/sh\n[ -e ${again} ] || exec touch ${again}\n${ends}`,
    0o755,
  );
  assert.equal(box.health('2', 'trial'), 1);
  assert.equal(box.set('2', 'good'), null);
});

test('a runtime that the end of another one stops does not count as one that works', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  box.fetch('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  box.start('2');
  // The service of b is gone at the fifth look, which is the last one. By then a
  // was looked at too, and it goes when b is stopped.
  const count = join(box.dir, 'count');
  const [a, b] = ['a', 'b'].map((id) => box.service(id)('failed'));
  box.write(
    'looks-canaveral-runtime-b.service',
    `echo >> ${count}\n[ $(wc -l < ${count}) != 5 ] || ${b}`,
  );
  box.write('stops-canaveral-runtime-b.service', a);
  assert.equal(box.health('2', 'trial'), 1);
  assert.match(box.states().a, /service failed or stopped/);
  assert.equal(box.set('2', 'good'), null);
});

test('a runtime that needs one that was stopped does not count as one that works', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  box.fetch('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  box.start('2');
  // The second check of b fails. The service of a stays up without b, and only
  // its check notices.
  const [again, gone] = ['again', 'gone'].map((name) => join(box.dir, name));
  box.service('b');
  box.write(
    'usr/lib/canaveral-runtimes/b/check',
    `#!/bin/sh\n[ -e ${again} ] || exec touch ${again}\nexit 1\n`,
    0o755,
  );
  box.write('stops-canaveral-runtime-b.service', `: > ${gone}\n`);
  box.write('usr/lib/canaveral-runtimes/a/check', `#!/bin/sh\n[ ! -e ${gone} ]\n`, 0o755);
  assert.equal(box.health('2', 'trial'), 1);
  assert.match(box.states().a, /check failed/);
});

test('a runtime that works has to work after an update, also without its note', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.start('1');
  box.write('sync-fails', 'exit 0\n');
  box.health('1');
  assert.equal(box.states().a, 'active');
  assert.ok(!existsSync(join(box.store, '1/worked')));
  rmSync(join(box.dir, 'sync-fails'));
  assert.equal(box.run('1', '--stage', '2').status, 0);
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
});

test('a new runtime that fills /run goes too', { skip: process.getuid() === 0 }, (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  box.fetch('1');
  box.start('1');
  // From the second check of b on, nothing can be written there.
  const again = join(box.dir, 'again');
  const run = join(box.dir, 'run/canaveral-os');
  const files = ['problems', 'active'].map((name) => join(run, 'runtimes', name));
  box.service('b');
  box.write(
    'usr/lib/canaveral-runtimes/b/check',
    `#!/bin/sh\n[ -e ${again} ] || exec touch ${again}\nchmod 400 ${files.join(' ')}\nchmod 500 ${run}/runtimes\nmkdir ${run}/runtimes.json.new\nexit 1\n`,
    0o755,
  );
  const result = box.health('1');
  for (const path of [join(run, 'runtimes'), ...files]) {
    chmodSync(path, 0o700);
  }
  rmSync(join(run, 'runtimes.json.new'), { recursive: true });
  assert.equal(result, 10);
  assert.match(box.read('asked-systemd'), /stop canaveral-runtime-b.service/);
  // An update does not take it for one that works.
  assert.equal(box.run('1', '--stage', '2').status, 0);
  breaks(box, 'b', '2');
  const { offered, result: next } = box.boot('2', 'trial');
  assert.deepEqual([offered, next], [['a'], 0]);
});

test('a /run without room does not reject a release', { skip: process.getuid() === 0 }, (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  box.start('2');
  const run = join(box.dir, 'run/canaveral-os');
  const paths = [run, join(run, 'runtimes'), join(run, 'runtimes/active')];
  for (const path of paths) {
    chmodSync(path, 0o500);
  }
  const result = box.health('2', 'trial');
  for (const path of paths) {
    chmodSync(path, 0o700);
  }
  assert.equal(result, 11);
  // It is known on the disk that the runtime works.
  assert.equal(box.set('2', 'good'), box.set('2', 'next'));
});

test(
  'a choice that cannot be fetched by itself keeps what is set aside',
  {
    skip: process.getuid() === 0,
  },
  (t) => {
    const box = machine(t);
    box.publish({ 1: ['a', 'b'] });
    box.choose('a');
    box.fetch('1');
    box.start('1');
    box.choose('a', 'b');
    const folder = join(box.dir, 'run/canaveral-os/runtimes');
    chmodSync(folder, 0o500);
    const result = box.health('1');
    chmodSync(folder, 0o700);
    assert.equal(result, 11);
    assert.doesNotMatch(box.read('asked-systemd'), /runtimes\.service/);
    // Nobody could note that it works, so it has no work until the next look.
    assert.ok(!existsSync(join(folder, 'ready')));
    assert.match(box.read('asked-systemd'), /start .*runtimes-retry/);
    assert.equal(box.run('1', '--retry').status, 0);
    assert.equal(box.read('run/canaveral-os/runtimes/ready'), 'a\n');
  },
);

test('a /run that is too full to load a service rejects no release and no runtime', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  box.service('a');
  box.write('no-reload');
  for (let time = 0; time < 4; time++) {
    const { offered, result, states } = box.boot('2', time ? 'working' : 'trial');
    assert.deepEqual([offered, result], [['a', 'b'], 11]);
    assert.match(states.a, /could not load/);
  }
  rmSync(join(box.dir, 'no-reload'));
  assert.deepEqual(box.boot('2').states, { a: 'active', b: 'active' });
});

test('a runtime that fails while /run is almost full rejects no release', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  breaks(box, 'a', '2');
  for (const [room, result] of [
    ['16777215 800000 790000', 11],
    ['99999999 800000 63', 11],
    ['16777216 800000 64', 1],
    ['16777216 0 0', 1],
  ]) {
    box.write('room', `${room}\n`);
    assert.equal(box.boot('2', 'trial').result, result, room);
  }
  // It was full when the runtimes were offered, and has room again after that.
  rmSync(join(box.dir, 'breaks-a-2'));
  box.write('room', '0 800000 0\n');
  box.write('usr/lib/canaveral-os/runtime-image', '#!/bin/sh\nexit 1\n', 0o755);
  assert.deepEqual(box.start('2'), []);
  rmSync(join(box.dir, 'room'));
  assert.equal(box.health('2', 'trial'), 11);
  assert.deepEqual(box.start('2'), []);
  assert.equal(box.health('2', 'trial'), 1);
});

test('a new runtime that fills /run and takes another one down goes with a restart', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  assert.deepEqual(box.start('2'), ['a', 'b']);
  breaks(box, 'a', '2');
  breaks(box, 'b', '2');
  box.write('room', '0 800000 790000\n');
  assert.equal(box.health('2', 'trial'), 10);
  rmSync(join(box.dir, 'room'));
  rmSync(join(box.dir, 'breaks-a-2'));
  const { offered, result, states } = box.boot('2');
  assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
  assert.match(states.b, /set aside/);
});

test('a new runtime is not blamed on an earlier release for one that a release breaks', (t) => {
  for (const guilty of [false, true]) {
    const box = machine(t);
    box.publish({ 1: ['a', 'b'], 2: ['a', 'b'], 3: ['a', 'b'] });
    box.choose('b');
    box.fetch('1');
    box.boot('1');
    box.choose('a', 'b');
    box.fetch('1');
    assert.equal(box.run('1', '--stage', '2').status, 0);
    breaks(box, 'b', '2');
    assert.deepEqual(box.start('2'), ['a', 'b']);
    assert.equal(box.health('2', 'trial'), 1);
    // The next try goes without the new one.
    if (guilty) {
      rmSync(join(box.dir, 'breaks-b-2'));
      assert.deepEqual(box.boot('2', 'trial').offered, ['b']);
      assert.equal(box.health('2', 'trial'), 0);
      assert.equal(box.run('2', '--stage', '3').status, 0);
      assert.deepEqual(box.boot('3', 'trial').offered, ['b']);
      continue;
    }
    assert.deepEqual([box.start('2'), box.health('2', 'trial')], [['b'], 1]);
    const { offered, result, states } = box.boot('1');
    assert.deepEqual([offered, result], [['a', 'b'], 0]);
    assert.deepEqual(states, { a: 'active', b: 'active' });
  }
});

test('nothing starts a runtime again that is set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  box.start('1');
  box.service('a');
  box.service('b');
  for (const type of ['path', 'socket', 'timer']) {
    box.write(`usr/lib/systemd/system/canaveral-runtime-b.${type}`);
  }
  breaks(box, 'b', '1');
  assert.equal(box.health('1'), 10);
  assert.deepEqual(box.read('asked-systemd').match(/(?<=^stop ).*/gm), [
    'canaveral-runtime-b.path',
    'canaveral-runtime-b.socket',
    'canaveral-runtime-b.timer',
    'canaveral-runtime-b.service',
  ]);
});

test('only the runtime that stops the machine in its second check is set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  box.fetch('1');
  for (let time = 0; time < 2; time++) {
    assert.deepEqual(box.start('1'), ['a', 'b']);
    const again = join(box.dir, `again-${time}`);
    box.write(
      'usr/lib/canaveral-runtimes/b/check',
      `#!/bin/sh\n[ -e ${again} ] || exec touch ${again}\nkill -9 "$PPID"\n`,
      0o755,
    );
    box.run('1', '--health', 'working');
  }
  const { offered, states } = box.boot('1');
  assert.deepEqual([offered, states.a], [['a'], 'active']);
  assert.match(states.b, /set aside/);
});

test('a power cut that empties the choice takes out no runtime', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  // Someone was about to choose b.
  box.choose();
  for (let time = 0; time < 2; time++) {
    const { offered, result, states } = box.boot('1');
    assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
    // Neither does it fetch anything by itself.
    assert.ok(!existsSync(join(box.dir, 'asked-systemd')));
  }
  // An update keeps it too.
  assert.equal(box.run('1', '--stage', '2').status, 0);
  assert.deepEqual(box.boot('2', 'trial').states, { a: 'active', b: 'available' });
  // It is a choice once somebody runs the command, for the other release too.
  box.fetch('2');
  assert.deepEqual([box.boot('2').offered, box.boot('1').offered], [[], []]);
});

test('a runtime that was active when an update came has to work with it', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  for (const ids of [['b'], ['a', 'b']]) {
    box.choose(...ids);
    box.fetch('1');
    if (ids.length === 1) {
      box.boot('1');
    }
  }
  // Without a fetch, so the set with both starts, and is not good.
  box.choose('a');
  assert.deepEqual(box.boot('1').offered, ['a']);
  box.choose('b');
  box.fetch('1');
  box.choose('a');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
});

test('a runtime that comes back is new for a release that an update brings too', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'], 2: ['a', 'b'] });
  for (const id of ['b', 'a']) {
    box.choose(id);
    box.fetch('1');
    box.boot('1');
  }
  box.choose('a', 'b');
  // The update comes before the running release fetches the choice.
  assert.equal(box.run('1', '--stage', '2').status, 0);
  breaks(box, 'b', '2');
  assert.equal(box.boot('2', 'trial').result, 10);
  const { offered, result, states } = box.boot('2', 'trial');
  assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
  assert.match(states.b, /set aside/);
});

test('a fetch that fails changes nothing of what worked', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  for (const id of ['b', 'a']) {
    box.choose(id);
    box.fetch('1');
    box.boot('1');
  }
  const worked = box.read('var/lib/canaveral-os/runtimes/1/worked');
  assert.equal(worked, 'a\nb\n');
  box.choose('a', 'b');
  // The disk fails once the notes of the new set are there.
  box.write('sync-fails', `grep -q . ${box.store}/1/set.*/untested\n`);
  assert.equal(box.run('1').status, 1);
  assert.equal(box.read('var/lib/canaveral-os/runtimes/1/worked'), worked);
  rmSync(join(box.dir, 'sync-fails'));
  // It has to show again that it works, and then it counts as before.
  box.fetch('1');
  assert.deepEqual(box.boot('1').states, { a: 'active', b: 'active' });
  breaks(box, 'b', '1');
  assert.equal(box.boot('1').result, 0);
});

test(
  'a disk that cannot be written keeps the old runtime instead of its replacement',
  { skip: process.getuid() === 0 },
  (t) => {
    const box = machine(t);
    box.publish({ 1: ['a', 'b'] });
    box.choose('a');
    box.fetch('1');
    box.boot('1');
    box.choose('b');
    box.fetch('1');
    box.writable(false);
    const { offered, result, states } = box.boot('1');
    assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
    assert.match(states.b, /cannot write to its disk/);
    box.writable(true);
    // From here the disk fails only after the start counted, so a is not there.
    assert.deepEqual(box.start('1'), ['b']);
    box.writable(false);
    assert.equal(box.health('1'), 0);
    assert.equal(box.states().b, 'active');
    box.writable(true);
    assert.deepEqual(box.boot('1').states, { a: 'available', b: 'active' });
  },
);

test('a runtime stays until the one that replaces it is there', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.choose('b');
  box.write('sync-fails', 'exit 0\n');
  assert.equal(box.run('1').status, 1);
  rmSync(join(box.dir, 'sync-fails'));
  const { offered, result, states } = box.boot('1');
  assert.deepEqual([offered, result, states.a], [['a'], 0, 'active']);
  box.fetch('1');
  assert.deepEqual(box.boot('1').offered, ['b']);
});

test('a runtime that did not work before is still known after another one was set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b', 'c', 'd'] });
  box.choose('b', 'c');
  box.fetch('1');
  box.boot('1');
  breaks(box, 'b', '1');
  box.boot('1');
  box.choose('a', 'b', 'c');
  box.fetch('1');
  box.start('1');
  clashes(box, 'c', 'a');
  assert.equal(box.health('1'), 10);
  box.choose('b', 'c', 'd');
  box.fetch('1');
  const { result, states } = box.boot('1');
  assert.deepEqual([result, states.c, states.d], [0, 'active', 'active']);
});

test('a new runtime does not go for one that already did not work', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('b');
  box.fetch('1');
  box.boot('1');
  breaks(box, 'b', '1');
  assert.equal(box.boot('1').result, 0);
  box.choose('a', 'b');
  box.fetch('1');
  for (let time = 0; time < 2; time++) {
    const { offered, result, states } = box.boot('1');
    assert.deepEqual([offered, result, states.a], [['a', 'b'], 0, 'active']);
    assert.match(states.b, /check failed/);
  }
});

test('the notes of a release that is gone reject no other one', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  breaks(box, 'a', '2');
  assert.equal(box.boot('2', 'trial').result, 1);
  // The power failed after its boot file went, and before its notes did.
  rmSync(join(box.dir, 'efi/EFI/Linux/canaveral_1.efi'));
  assert.equal(box.boot('2', 'trial').result, 0);
});

test('a disk that fails at any moment leaves a whole set', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  const old = box.set('1', 'good');
  const next = join(box.store, '1/next');
  box.choose('a', 'b');
  // The set itself does not reach the disk.
  box.write('sync-fails', 'exit 0\n');
  assert.equal(box.run('1').status, 1);
  assert.equal(box.set('1', 'next'), old);
  // The link changed, and only then the disk failed: both sets stay. The old one
  // here is not good yet, so that only the link names it.
  rmSync(join(box.dir, 'sync-fails'));
  box.fetch('1');
  const waits = box.set('1', 'next');
  assert.notEqual(waits, old);
  box.write('sync-fails', `[ "$(readlink ${next})" != "${readlinkSync(next)}" ]\n`);
  assert.equal(box.run('1').status, 1);
  const made = box.set('1', 'next');
  assert.notEqual(made, waits);
  // Nothing goes before the disk works again.
  box.write('sync-fails', 'exit 0\n');
  assert.equal(box.run('1').status, 1);
  for (const set of [old, waits, made]) {
    assert.ok(existsSync(join(set, 'ids')), set);
  }
  rmSync(join(box.dir, 'sync-fails'));
  box.fetch('1');
  assert.deepEqual(box.boot('1').offered, ['a', 'b']);
});

test(
  'a set without its notes about new runtimes is not used',
  { skip: process.getuid() === 0 },
  (t) => {
    const box = machine(t);
    box.publish({ 1: ['a', 'b'] });
    box.choose('a');
    box.fetch('1');
    box.boot('1');
    const old = box.set('1', 'next');
    box.choose('a', 'b');
    // The notes cannot be written, although everything before them could.
    box.write(
      'swap',
      `for set in ${box.store}/1/set.*; do [ -e "$set/ids" ] || mkdir -p "$set/untested"; done\n`,
    );
    const { status, stderr } = box.run('1');
    assert.equal(status, 1);
    assert.match(stderr, /cannot write the runtimes to its disk/);
    assert.equal(box.set('1', 'next'), old);
  },
);

test('a choice that changes during the download counts', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a');
  box.write('swap', `echo b > ${box.dir}/var/lib/canaveral-os/runtimes.conf\n`);
  box.fetch('1');
  assert.deepEqual(box.boot('1').offered, ['b']);
});

test('a machine where nothing is chosen learns what it can choose, and fetches none of it', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  const offer = () => {
    rmSync(join(box.dir, 'asked'), { force: true });
    const { status, stderr } = box.run('1', '--offer');
    assert.equal(status, 0, stderr);
    return existsSync(join(box.dir, 'asked')) ? box.read('asked') : '';
  };
  // The server lacks a description, so the next look asks for that one again.
  const lacks = join(box.dir, 'server', box.name('1', 'b', 'json'));
  rmSync(lacks);
  offer();
  assert.deepEqual(box.states(), { a: 'available' });
  box.publish({ 1: ['a', 'b'] });
  assert.ok(!offer().includes('.raw'));
  assert.deepEqual(box.states(), { a: 'available', b: 'available' });
  assert.equal(offer(), '');
  assert.ok(!existsSync(join(box.dir, 'asked-systemd')));
  // It still knows after a start, without the server.
  rmSync(join(box.dir, 'server'), { recursive: true });
  assert.deepEqual(box.boot('1'), {
    offered: [],
    result: 0,
    states: { a: 'available', b: 'available' },
  });
  assert.equal(offer(), '');
});

test('a machine learns what it can choose once its track has its release', (t) => {
  const box = machine(t);
  box.publish({ 2: ['a'] });
  const offer = () => assert.equal(box.run('1', '--offer').status, 0);
  offer();
  assert.deepEqual(box.states(), {});
  // A start in between does not settle it either.
  box.boot('1');
  offer();
  assert.deepEqual(box.states(), {});
  box.publish({ 1: ['a'], 2: ['a'] });
  offer();
  assert.deepEqual(box.states(), { a: 'available' });
});

test('a look at what is offered leaves a choice to whoever made it', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'] });
  box.choose('a');
  const asked = () => existsSync(join(box.dir, 'asked-systemd'));
  const offer = () => assert.equal(box.run('1', '--offer').status, 0);
  offer();
  assert.equal(box.set('1', 'next'), null);
  assert.ok(!existsSync(join(box.dir, 'asked')) && !asked());
  // When the fetch failed, for example without a server, it starts again.
  box.write('state-canaveral-os-runtimes.service', 'ActiveState=failed\n');
  offer();
  assert.equal(box.read('asked-systemd'), 'start --no-block canaveral-os-runtimes.service\n');
  const again = (expected) => {
    rmSync(join(box.dir, 'asked-systemd'), { force: true });
    offer();
    assert.equal(asked(), expected);
  };
  box.fetch('1');
  again(false);
  // A release that waits for the next start also has to have it.
  const waits = 'efi/EFI/Linux/canaveral_2+3-0.efi';
  box.write(waits);
  again(true);
  rmSync(join(box.dir, waits));
  again(false);
  // So does the description of another one that is on offer.
  box.publish({ 1: ['a', 'b'] });
  rmSync(join(box.store, '1'), { recursive: true });
  rmSync(join(box.dir, 'server', box.name('1', 'b', 'json')));
  box.fetch('1');
  assert.deepEqual(box.states(), { a: 'chosen' });
  again(false);
  // That starts no fetch, which would also ask for the restart once more.
  box.publish({ 1: ['a', 'b'] });
  again(false);
  assert.deepEqual(box.states(), { a: 'chosen', b: 'available' });
});

test('a new choice of what was set aside is tried again for a release that waits', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  box.write('var/lib/canaveral-os/runtimes/aside', 'a\n');
  assert.equal(box.run('1', '--stage', '2').status, 0);
  const has = () => existsSync(join(box.store, '2/next', box.name('2', 'a', 'raw')));
  const looks = () => {
    rmSync(join(box.dir, 'asked-systemd'), { force: true });
    assert.equal(box.run('1', '--offer').status, 0);
    return existsSync(join(box.dir, 'asked-systemd'));
  };
  box.write('state-canaveral-os-runtimes.service', 'ActiveState=failed\n');
  const image = join(box.dir, 'server', box.name('2', 'a', 'raw'));
  rmSync(image);
  assert.equal(box.run('1').status, 1);
  assert.ok(!existsSync(join(box.store, 'aside')) && !has());
  // A restart now would start the one that lacks it, so nobody is told otherwise.
  assert.match(box.states().a, /Runtime a did not arrive.* Release 2 is installed/);
  // The ids are the same. So only the note says that this one lacks something.
  assert.ok(looks());
  // A start without it in between does not take the choice back.
  box.write('var/lib/canaveral-os/runtimes/aside', 'a\n');
  box.publish({ 1: ['a'], 2: ['a'] });
  const { status, stderr } = box.run('1');
  assert.equal(status, 0, stderr);
  assert.ok(has() && !existsSync(join(box.store, 'aside')));
  assert.equal(box.states().a, 'chosen');
  assert.ok(!looks());
});

test('a release that waits and cannot get one of the new runtimes gets none of them', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b', 'c'], 2: ['a', 'b', 'c'] });
  box.choose('a');
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  assert.equal(box.run('1').status, 0);
  box.choose('a', 'b', 'c');
  rmSync(join(box.dir, 'server', box.name('2', 'c', 'raw')));
  assert.equal(box.run('1').status, 1);
  const { a, b, c } = box.states();
  assert.equal(a, 'chosen');
  for (const lost of [b, c]) {
    assert.match(lost, /Runtime c did not arrive.* Release 2 is installed/);
  }
});

test('a new runtime that came with one that did not arrive does not start either', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  box.choose('a', 'b');
  const image = join(box.dir, 'server', box.name('1', 'b', 'raw'));
  rmSync(image);
  assert.equal(box.run('1').status, 1);
  for (const lost of Object.values(box.states())) {
    assert.match(lost, /Runtime b did not arrive/);
  }
});

test('whoever chooses can take the choice back before an update sees it', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  const note = 'var/lib/canaveral-os/runtimes.again';
  box.write('var/lib/canaveral-os/runtimes/aside', 'a\n');
  box.write(note);
  // The lock is free once the one who chose is done, which took the note away.
  box.write('bin/flock', `#!/bin/sh\nrm -f ${box.dir}/${note}\n`, 0o755);
  assert.equal(box.run('1', '--stage', '2').status, 0);
  assert.ok(existsSync(join(box.store, 'aside')));
  assert.ok(!existsSync(join(box.store, '1/again')));
});

test('a choice that somebody takes back after the fetch restarts nothing', (t) => {
  for (const change of ['echo a > runtimes.conf', ': > runtimes.again']) {
    const box = machine(t);
    box.publish({ 1: ['a', 'b'] });
    box.choose('a', 'b');
    // The lock that comes after the list is published is the one of the restart.
    box.write(
      'bin/flock',
      `#!/bin/sh
grep -q '"state":"chosen"' ${box.dir}/run/canaveral-os/runtimes.json 2>/dev/null || exit 0
cd ${box.dir}/var/lib/canaveral-os && ${change}
`,
      0o755,
    );
    const { status, stderr } = box.run('1');
    assert.equal(status, 0, stderr);
    assert.match(stderr, /the choice changed meanwhile/);
    assert.ok(!existsSync(join(box.dir, 'asked-systemd')));
  }
});

test('a shutdown that somebody asked for stays one when a fetch ends', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'] });
  box.choose('a');
  const asked = () => existsSync(join(box.dir, 'asked-systemd'));
  const marker = 'run/canaveral-os/restart';
  box.write(marker, 'an operation');
  assert.equal(box.run('1').status, 0);
  assert.ok(!asked());
  assert.equal(box.read(marker), 'an operation');
  // It did not happen.
  const before = Date.now() / 1000 - 600;
  utimesSync(join(box.dir, marker), before, before);
  assert.equal(box.run('1').status, 0);
  assert.ok(asked());
  assert.equal(box.read(marker), 'runtimes\n');
});

test('a staged runtime that was damaged does not start with the next restart', (t) => {
  const box = machine(t);
  box.write('var/lib/canaveral-os/update.conf', 'track=dev\nrestart=no\n');
  box.publish({ 1: ['a'] });
  box.choose('a');
  assert.equal(box.run('1').status, 0);
  const list = join(box.dir, 'server/SHA256SUMS');
  rmSync(list);
  // Without the server it still has the whole one.
  assert.equal(box.run('1').status, 0);
  assert.equal(box.states().a, 'chosen');
  writeFileSync(join(box.store, '1/next', box.name('1', 'a', 'raw')), 'damaged');
  assert.equal(box.run('1').status, 1);
  assert.match(box.states().a, /did not send the signed list/);
});

test('one damaged runtime takes the others of its set with it, as the next start does', (t) => {
  const box = machine(t);
  box.write('var/lib/canaveral-os/update.conf', 'track=dev\nrestart=no\n');
  box.publish({ 1: ['a', 'b', 'c'] });
  box.choose('c');
  box.fetch('1');
  box.boot('1');
  box.choose('a', 'b', 'c');
  box.fetch('1');
  rmSync(join(box.dir, 'server/SHA256SUMS'));
  writeFileSync(join(box.store, '1/next', box.name('1', 'a', 'raw')), 'damaged');
  assert.equal(box.run('1').status, 1);
  const { a, b, c } = box.states();
  assert.match(a, /did not send the signed list/);
  assert.match(b, /did not send the signed list/);
  assert.equal(c, 'active');
  assert.deepEqual(box.boot('1').offered, ['c']);
});

test('a runtime that the staged list of ids lost does not start with the next restart', (t) => {
  const box = machine(t);
  box.write('var/lib/canaveral-os/update.conf', 'track=dev\nrestart=no\n');
  box.publish({ 1: ['a', 'b', 'd'] });
  box.choose('a', 'b');
  box.fetch('1');
  writeFileSync(join(box.store, '1/next/ids'), 'a\n');
  box.choose('a', 'b', 'd');
  rmSync(join(box.dir, 'server/SHA256SUMS'));
  assert.equal(box.run('1').status, 1);
  const { a, b, d } = box.states();
  assert.equal(a, 'chosen');
  assert.match(b, /did not send the signed list/);
  assert.match(d, /did not send the signed list/);
  assert.deepEqual(box.boot('1').offered, ['a']);
});

test('what the last good set of a waiting release leaves out is not promised', (t) => {
  const box = machine(t);
  box.write('var/lib/canaveral-os/update.conf', 'track=dev\nrestart=no\n');
  box.publish({ 1: ['a', 'b', 'c'], 2: ['a', 'b', 'c'] });
  box.choose('a', 'b');
  box.fetch('1');
  breaks(box, 'b', '1');
  // It works without b, which stays in the good set as one that did not.
  box.boot('1');
  box.boot('1');
  assert.deepEqual(box.boot('1').offered, ['a']);
  assert.equal(box.set('1', 'good'), box.set('1', 'next'));
  box.boot('2');
  // Someone goes back to 1, and chooses while it waits.
  rmSync(join(box.dir, 'efi/EFI/Linux/canaveral_1.efi'));
  box.write('efi/EFI/Linux/canaveral_1+3-0.efi');
  box.choose('a', 'b', 'c');
  box.write('var/lib/canaveral-os/runtimes.again');
  rmSync(join(box.dir, 'server', box.name('1', 'c', 'raw')));
  assert.equal(box.run('2').status, 1);
  const { b, c } = box.states();
  assert.match(c, /Runtime c did not arrive/);
  assert.match(b, /Runtime c did not arrive/);
});

test('a runtime for another kind of machine restarts nothing', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a', 'b'] });
  const list = join(box.dir, 'server/SHA256SUMS');
  const other = 'b 1 arm64\n';
  const image = join(box.dir, 'server', box.name('1', 'b', 'raw'));
  const changed = readFileSync(list, 'utf8').replace(sum(readFileSync(image)), sum(other));
  writeFileSync(image, other);
  writeFileSync(list, changed);
  writeFileSync(`${list}.gpg`, [sum(changed), ...good, ''].join('\n'));
  box.choose('a', 'b');
  assert.equal(box.run('1').status, 1);
  for (const lost of Object.values(box.states())) {
    assert.match(lost, /Runtime b is made for something else/);
  }
  assert.ok(!existsSync(join(box.dir, 'asked-systemd')));
});

test('a runtime that works now does not take a new one with it after a failed fetch', (t) => {
  const box = machine(t);
  box.write('var/lib/canaveral-os/update.conf', 'track=dev\nrestart=no\n');
  box.publish({ 1: ['a', 'b', 'c'] });
  box.choose('a');
  box.fetch('1');
  box.boot('1');
  box.write('merged-a');
  box.choose('a', 'b');
  assert.equal(box.run('1').status, 0);
  box.choose('a', 'b', 'c');
  rmSync(join(box.dir, 'server', box.name('1', 'c', 'raw')));
  assert.equal(box.run('1').status, 1);
  const { a, b, c } = box.states();
  assert.deepEqual([a, b], ['active', 'chosen']);
  assert.match(c, /Runtime c did not arrive/);
});

test('a runtime starts with the next restart only once the release of that start has it', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  assert.equal(box.run('1', '--offer').status, 0);
  box.write('efi/EFI/Linux/canaveral_2+3-0.efi');
  const pull = box.read('usr/lib/systemd/systemd-pull');
  const during = join(box.dir, 'during');
  box.write(
    'usr/lib/systemd/systemd-pull',
    pull.replace(
      '\n',
      `\ncase "$4" in *_2.runtime-a*.raw) cat ${box.dir}/run/canaveral-os/runtimes.json > ${during} || : > ${during} ;; esac\n`,
    ),
    0o755,
  );
  assert.equal(box.run('1').status, 0);
  assert.ok(existsSync(during) && !box.read('during').includes('"chosen"'));
  assert.equal(box.states().a, 'chosen');
});

test('an update that holds the lock also takes a new choice of what was set aside', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'], 2: ['a'] });
  box.choose('a');
  box.write('var/lib/canaveral-os/runtimes/aside', 'a\n');
  const has = (version) =>
    existsSync(join(box.store, version, 'next', box.name(version, 'a', 'raw')));
  const stage = () => assert.equal(box.run('1', '--stage', '2').status, 0);
  stage();
  assert.ok(!has('2'));
  box.write('var/lib/canaveral-os/runtimes.again');
  stage();
  assert.ok(has('2') && !existsSync(join(box.store, 'aside')));
  assert.ok(!existsSync(join(box.dir, 'var/lib/canaveral-os/runtimes.again')));
  // The running one still has to have it, when its own fetch never began.
  box.write('state-canaveral-os-runtimes.service', 'ActiveState=inactive\n');
  assert.equal(box.run('1', '--offer').status, 0);
  assert.ok(existsSync(join(box.dir, 'asked-systemd')));
  assert.equal(box.run('1').status, 0);
  assert.ok(has('1'));
});

test('an update does not wait for the offer of its release when nothing is chosen', (t) => {
  const box = machine(t);
  box.publish({ 1: ['a'] }, { expires: '2000-01-01' });
  const { status, stdout, stderr } = box.run('1', '--stage', '2');
  assert.deepEqual([status, stdout], [0, '']);
  assert.match(stderr, /no longer valid/);
  box.choose('a');
  assert.equal(box.run('1', '--stage', '2').status, 1);
});
