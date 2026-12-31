// Tests the local cluster runner without Canaveral programs: its arguments,
// and that nothing stays behind however it ends.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

import { Children, parseArgs, retryable } from './local-cluster.mjs';

const runner = fileURLToPath(new URL('local-cluster.mjs', import.meta.url));

test('local cluster arguments are checked before anything starts', () => {
  const { nodes, minutes, command } = parseArgs([
    '--nodes=5',
    '--minutes=2',
    '--',
    'echo',
    '--nodes=9',
  ]);
  assert.deepEqual(
    { nodes, minutes, command },
    { nodes: 5, minutes: 2, command: ['echo', '--nodes=9'] },
  );
  assert.equal(parseArgs([]).nodes, 3);
  for (const args of [
    ['--nodes=2'],
    ['--nodes=x'],
    ['--minutes=0'],
    ['--minutes=1441'],
    ['--'],
    ['--', ''],
    ['three'],
  ]) {
    assert.throws(() => parseArgs(args), undefined, args.join(' '));
    assert.equal(spawnSync(process.execPath, [runner, ...args]).status, 2);
  }
});

test('local cluster repeats only refusals that can pass', () => {
  assert.ok(retryable(503, null));
  assert.ok(retryable(409, { code: 'operation_conflict' }));
  assert.ok(!retryable(409, { code: 'version_conflict' }));
  assert.ok(!retryable(403, { code: 'forbidden' }));
});

const alive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};
async function within(what, check) {
  for (let i = 0; i < 200; i++) {
    if (check()) {
      return;
    }
    await delay(50);
  }
  assert.fail(`Not within ten seconds: ${what}`);
}

// The stand-in programs end by themselves after a minute, so a failed test
// leaves none for long and no test kills by process id. A test stops waiting
// well before that, or a program that was left running would look ended.
const limited = { timeout: 30_000 };

// A daemon that never reports a listener keeps the runner waiting for it.
async function hung(t) {
  const root = mkdtempSync(join(tmpdir(), 'cvl-local-test-'));
  const bin = join(root, 'bin');
  const temporary = join(root, 'tmp');
  const pidFile = join(root, 'pid');
  mkdirSync(bin);
  mkdirSync(temporary);
  writeFileSync(
    join(bin, 'canaverald'),
    `#!/bin/sh\necho $$ >'${pidFile}.new'\nmv '${pidFile}.new' '${pidFile}'\nexec sleep 60\n`,
  );
  writeFileSync(join(bin, 'canaveral'), '#!/bin/sh\nexit 1\n');
  for (const name of readdirSync(bin)) {
    chmodSync(join(bin, name), 0o755);
  }
  const child = spawn(process.execPath, [runner, `--bin-dir=${bin}`], {
    stdio: 'ignore',
    env: { ...process.env, TMPDIR: temporary },
  });
  const ended = new Promise((done) => child.once('exit', (code, signal) => done(code ?? signal)));
  t.after(() => {
    child.kill('SIGKILL');
    rmSync(root, { recursive: true, force: true });
  });
  await within('the node starts', () => existsSync(pidFile));
  const pid = Number(readFileSync(pidFile, 'utf8'));
  assert.ok(alive(pid));
  assert.equal(readdirSync(temporary).length, 1);
  return { child, ended, pid, temporary };
}

for (const [signal, result] of [
  ['SIGINT', 130],
  ['SIGHUP', 129],
  ['SIGTERM', 143],
  ['SIGKILL', 'SIGKILL'],
]) {
  test(`local cluster leaves no node or file behind after ${signal}`, limited, async (t) => {
    const { child, ended, pid, temporary } = await hung(t);
    child.kill(signal);
    assert.equal(await ended, result);
    await within('the node ends', () => !alive(pid));
    await within('the files are removed', () => readdirSync(temporary).length === 0);
  });
}

test(
  'local cluster leaves nothing behind when it is killed while it starts',
  limited,
  async (t) => {
    const root = mkdtempSync(join(tmpdir(), 'cvl-local-test-'));
    const bin = join(root, 'bin');
    const temporary = join(root, 'tmp');
    const pids = join(root, 'pids');
    for (const directory of [bin, temporary, pids]) {
      mkdirSync(directory);
    }
    writeFileSync(join(bin, 'canaverald'), `#!/bin/sh\n: >'${pids}/'$$\nexec sleep 60\n`, {
      mode: 0o755,
    });
    writeFileSync(join(bin, 'canaveral'), '#!/bin/sh\nexit 1\n', { mode: 0o755 });
    const started = () => readdirSync(pids).map(Number);
    t.after(() => {
      rmSync(root, { recursive: true, force: true });
    });
    await Promise.all(
      Array.from({ length: 12 }, async (_, step) => {
        const child = spawn(process.execPath, [runner, `--bin-dir=${bin}`], {
          stdio: 'ignore',
          env: { ...process.env, TMPDIR: temporary },
        });
        const ended = new Promise((done) => child.once('exit', done));
        await delay(step * 40);
        child.kill('SIGKILL');
        await ended;
      }),
    );
    // A supervisor that had just started may still make its directory.
    let quiet = 0;
    await within('every node and directory is gone', () => {
      quiet = readdirSync(temporary).length === 0 && !started().some(alive) ? quiet + 1 : 0;
      return quiet === 20;
    });
  },
);

test('local cluster signals only children that have not ended', limited, async () => {
  const children = new Children();
  const options = { stdio: 'ignore' };
  const gone = await children.spawn('/bin/sh', ['-c', 'exit 0'], options);
  await new Promise((done) => gone.once('exit', done));
  const signals = [];
  gone.kill = (signal) => signals.push(signal);
  const running = await children.spawn('/bin/sleep', ['60'], options);
  await children.stop();
  assert.deepEqual(signals, []);
  await assert.rejects(children.kill(gone), /already ended/);
  assert.equal(running.signalCode, 'SIGTERM');
  await assert.rejects(children.spawn('/bin/sleep', ['60'], options), /stopping/);
  await assert.rejects(new Children().spawn('/nonexistent/canaverald', [], options), /ENOENT/);
});

test('local cluster ends the command with the programs it started', limited, async () => {
  const children = new Children();
  const command = await children.spawn(
    '/bin/sh',
    ['-c', '(trap "" TERM; echo started; exec sleep 60) & wait'],
    { detached: true, stdio: ['ignore', 'pipe', 'ignore'] },
  );
  // The pipe closes only once the program in the background has ended too,
  // which ignores SIGTERM.
  const closed = new Promise((done) => command.once('close', done));
  await new Promise((done) => command.stdout.once('data', done));
  await children.stop();
  await closed;
});

for (const [what, script] of [
  ['a node fails to start', 'exit 1'],
  // The next line of its log then has no directory to go to.
  [
    'a log cannot be written',
    'mv "$(dirname "$7")" "$(dirname "$7").gone"; echo lost >&2; exec sleep 60',
  ],
]) {
  test(`local cluster ends and leaves nothing behind when ${what}`, limited, async (t) => {
    const root = mkdtempSync(join(tmpdir(), 'cvl-local-test-'));
    const bin = join(root, 'bin');
    const temporary = join(root, 'tmp');
    const pidFile = join(root, 'pid');
    mkdirSync(bin);
    mkdirSync(temporary);
    writeFileSync(join(bin, 'canaverald'), `#!/bin/sh\necho $$ >'${pidFile}'\n${script}\n`, {
      mode: 0o755,
    });
    writeFileSync(join(bin, 'canaveral'), '#!/bin/sh\nexit 1\n', { mode: 0o755 });
    t.after(() => rmSync(root, { recursive: true, force: true }));
    const { status, stderr } = spawnSync(process.execPath, [runner, `--bin-dir=${bin}`], {
      encoding: 'utf8',
      timeout: 20_000,
      env: { ...process.env, TMPDIR: temporary },
    });
    assert.equal(status, 1, stderr);
    assert.match(stderr, what.startsWith('a log') ? /Failed: ENOENT/ : /Failed: node-1 ended/);
    assert.ok(!alive(Number(readFileSync(pidFile, 'utf8'))));
    assert.deepEqual(readdirSync(temporary), []);
  });
}
