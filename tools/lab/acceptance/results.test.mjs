import assert from 'node:assert/strict';
import { test } from 'node:test';
import { unrun } from './results.mjs';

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
  assert.match(log, /credential: \[encoded text omitted\]/);
  assert.doesNotMatch(log, /private material|BEGIN|a{32}/);
  assert.ok(log.split('\n').every(line => line.startsWith('| ')));
});
