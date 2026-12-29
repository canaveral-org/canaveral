import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { unrun } from './results.mjs';

test('disk inspection separates matches, read errors and a vanished file', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-disk-scan-test-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const data = join(tmp, 'data');
  const bin = join(tmp, 'bin');
  mkdirSync(data);
  mkdirSync(bin);
  const fixture = 'synthetic-fixture-value';
  const path = join(data, 'matching-file');
  writeFileSync(path, fixture);
  writeFileSync(join(bin, 'grep'), `#!/usr/bin/env bash
file=\${!#}
case "$file" in
  */vanished) rm -f -- "$file"; printf 'attempt\\n' >>"$CVL_TEST_ATTEMPTS"; exit 2 ;;
  */bad) exit 2 ;;
esac
exec /usr/bin/grep "$@"
`, {mode: 0o700});
  let script = readFileSync(new URL('./scan-disk.sh', import.meta.url), 'utf8')
    .replace('/dev/shm/cvl-disk-scan.XXXXXXXX', '"$TMPDIR"/cvl-disk-scan.XXXXXXXX');
  if (process.platform === 'darwin') script = script.replace(' -ignore_readdir_race', '');
  const attempts = join(tmp, 'attempts');
  const run = () => spawnSync('bash', ['-c', script, 'bash', data], {
    encoding: 'utf8',
    input: fixture + '\n',
    env: {...process.env, TMPDIR: tmp, CVL_TEST_ATTEMPTS: attempts, PATH: `${bin}:${process.env.PATH}`},
  });
  let result = run();
  assert.equal(result.status, 3, result.stderr);
  assert.match(result.stdout, /^match path=.*matching-file/);
  assert.ok(!result.stdout.includes(fixture));
  rmSync(path);
  writeFileSync(join(data, 'vanished'), '');
  result = run();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, '');
  assert.equal(readFileSync(attempts, 'utf8'), 'attempt\nattempt\n');
  writeFileSync(join(data, 'bad'), '');
  result = run();
  assert.equal(result.status, 2, result.stderr);
  assert.match(result.stdout, /^read_error path=.*bad/);
  assert.ok(!result.stdout.includes(fixture));
});

test('three-node inventory marks every check not run and supports individual groups', () => {
  const results = unrun('all', 'no guests');
  const counts = {A: 9, B: 3, C: 6, D: 5, E: 5, F: 3, G: 5, H: 8, promotion: 2};
  assert.equal(results.length, 46);
  assert.equal(new Set(results.map(({group, check}) => `${group}:${check}`)).size, results.length);
  for (const [group, count] of Object.entries(counts)) {
    const selected = unrun(group, 'no guests');
    assert.equal(selected.length, count);
    assert.deepEqual(selected, results.filter(result => result.group === group));
  }
  assert.ok(results.every(result => result.status === 'not run' && result.reason === 'no guests'));
});

test('three-node inventory rejects unsupported group names', () => {
  for (const invalid of ['', 'a', 'ABC', 'constructor', '../lab']) {
    assert.throws(() => unrun(invalid, 'no guests'), /choose all or A through H/);
  }
});

test('three-node summary distinguishes observed checks from checks never reached', async () => {
  const { summarize } = await import('./summary.mjs');
  const summary = summarize([
    { preflight: 'cluster', status: 'fail', exit: 1 },
    { group: 'A', check: 'plan before mutation', status: 'pass', measurement: 'steps=5' },
  ]);
  assert.match(summary, /\| cluster \| fail \| 1 \|/);
  assert.match(summary, /\| A \| plan before mutation \| pass \| steps=5 \|/);
  assert.match(summary, /\| H \| stop and resume \| not run \| no observation \|/);
  assert.equal((summary.match(/\| not run \|/g) ?? []).length, 45);
});

test('a missing matrix result marks the selected group and its checks as missing', async () => {
  const { collect, completeResults } = await import('./summary.mjs');
  const records = collect('/nonexistent/acceptance-results', ['H']);
  const results = completeResults(records, ['H']);
  assert.deepEqual(results[0], {lane: 'H', preflight: 'result artifact missing', status: 'fail'});
  assert.equal(results.length, 9);
  assert.ok(results.slice(1).every(row => row.group === 'H' && row.status === 'not run'));
});

test('guest diagnostics redact secrets and prefix guest output', async () => {
  const { safeTail } = await import('./diagnostics.mjs');
  const log = safeTail(['old', 'cloud-init step failed', 'secret token missing', 'control_leader_address_unavailable', '::warning::guest message',
    '-----BEGIN OPENSSH PRIVATE KEY-----', 'private material', '-----END OPENSSH PRIVATE KEY-----',
    `credential: ${'a'.repeat(65)}`].join('\n'), 5);
  assert.match(log, /\| ::warning::guest message/);
  assert.match(log, /secret token missing/);
  assert.match(log, /control_leader_address_unavailable/);
  assert.match(log, /\[sensitive line omitted\]/);
  assert.doesNotMatch(log, /private material|BEGIN|a{32}/);
  assert.ok(log.split('\n').every(line => line.startsWith('| ')));
});
