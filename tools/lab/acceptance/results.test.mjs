import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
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
  */bad|*/netns) exit 2 ;;
esac
exec /usr/bin/grep "$@"
`, {mode: 0o700});
  writeFileSync(join(bin, 'stat'), `#!/usr/bin/env bash
case "\${!#}" in
  */namespace/netns) echo nsfs ;;
  *) echo ext4 ;;
esac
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
  assert.match(result.stdout, /files_scanned=1 nsfs_skipped=0/);
  assert.ok(!result.stdout.includes(fixture));
  rmSync(path);
  writeFileSync(join(data, 'vanished'), '');
  result = run();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'files_scanned=0 nsfs_skipped=0\n');
  assert.equal(readFileSync(attempts, 'utf8'), 'attempt\nattempt\n');
  writeFileSync(join(data, 'bad'), '');
  result = run();
  assert.equal(result.status, 2, result.stderr);
  assert.match(result.stdout, /^read_error path=.*bad/);
  assert.ok(!result.stdout.includes(fixture));
  rmSync(join(data, 'bad'));
  mkdirSync(join(data, 'namespace'));
  writeFileSync(join(data, 'namespace', 'netns'), '');
  writeFileSync(join(data, 'plain'), 'test data');
  result = run();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'files_scanned=1 nsfs_skipped=1\n');
  mkdirSync(join(data, 'ordinary'));
  writeFileSync(join(data, 'ordinary', 'netns'), '');
  result = run();
  assert.equal(result.status, 2, result.stderr);
  assert.match(result.stdout, /^read_error path=.*ordinary\/netns/m);
  assert.match(result.stdout, /files_scanned=1 nsfs_skipped=1/);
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

test('HTTPS settling uses three fresh and agreeing daemon reports', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-https-status-test-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const ssh = join(tmp, 'ssh');
  writeFileSync(ssh, `#!/usr/bin/env bash
set -euo pipefail
address=$1
shift
[[ $1 == sudo && $2 == -n && $3 == bash && $4 == -euc ]]
[[ $5 == *'cat /run/canaveral-core/status.json'* ]]
cat "$CVL_REPORT_FIXTURE/$address"
`, {mode: 0o700});
  const leader = '00000000-0000-0000-0000-000000000003';
  // Report and RaftLeader wire names from local_status.rs, with fixed times.
  const sample = (address, status = {status: 'known', nodeId: leader, term: 4}, reportedAt = 104) => {
    const report = {stateDirectory: '/var/lib/canaveral-core/store', reportedAt, schemaVersion: null,
      lastApplied: 11, snapshotBuildFailures: null, snapshotLastIndex: null, raftRunning: true,
      raftLeader: status, member: false};
    writeFileSync(join(tmp, address), '105 102\n' + JSON.stringify(report));
  };
  const settle = (script, nodes = 'one two three host') => spawnSync('bash', ['-euc',
    'set -o pipefail; source "$CVL_CONTROL_HELPERS"; sleep() { :; }; ' + script], {
    encoding: 'utf8',
    env: {...process.env, CVL_SSH: ssh, CVL_NODES: nodes, CVL_REPORT_FIXTURE: tmp,
      CVL_CONTROL_HELPERS: fileURLToPath(new URL('./control.sh', import.meta.url))},
  });
  for (const address of ['one', 'two', 'three']) sample(address);
  const known = settle('settled_control_term');
  assert.equal(known.status, 0, known.stderr);
  assert.deepEqual(JSON.parse(known.stdout), [leader, 4]);
  assert.equal(settle('settled_control').status, 0);
  assert.equal(settle('settled_control', 'one two').status, 1);

  sample('two', {status: 'known', nodeId: leader, term: 6});
  assert.equal(settle('settled_control').status, 1);
  sample('two', {status: 'unknown', reason: 'quorum_unavailable'});
  assert.equal(settle('settled_control').status, 1);
  sample('two', {status: 'known', nodeId: leader, term: 4}, 102);
  assert.equal(settle('settled_control').status, 1);

  const diagnostics = settle('wait_for() { return 1; }; wait_for_control 1');
  assert.equal(diagnostics.status, 1);
  assert.equal((diagnostics.stderr.match(/^control /gm) ?? []).length, 3);
  assert.match(diagnostics.stderr, /control two leader: .*"status":"stale"/);
  assert.doesNotMatch(diagnostics.stderr, /stateDirectory/);
});

test('membership retries address the current leader and retain the operation', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-membership-route-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const ssh = join(tmp, 'ssh');
  writeFileSync(ssh, `#!/usr/bin/env bash
printf '%s\n' "$*" >>"$CVL_TEST_TMP/tunnels"
exec sleep 10
`, {mode: 0o700});
  writeFileSync(join(tmp, 'nodes.tsv'), '172.30.57.11 leader-a\n172.30.57.12 leader-b\n');
  const promotion = fileURLToPath(new URL('./group-promotion.sh', import.meta.url));
  const result = spawnSync('bash', ['-euc', `
    here=$(dirname "$CVL_PROMOTION")
    scratch=$CVL_TEST_TMP
    source "$CVL_PROMOTION"
    settled_control_term() { printf '["%s",1]\\n' "$current"; }
    wait_for() {
      for attempt in {1..100}; do
        if [[ $(wc -l <"$scratch/tunnels" 2>/dev/null || true) -ge $expected ]]; then return; fi
        sleep .01
      done
      return 1
    }
    api() { printf '%s %s\\n' "$CVL_PORT" "$*"; }
    : >"$scratch/tunnels"
    current=leader-a expected=1 member_request same-id '{"action":"prepare"}'
    current=leader-b expected=2 member_request same-id '{"action":"prepare"}'
  `], {encoding: 'utf8', env: {...process.env, CVL_PROMOTION: promotion,
    CVL_TEST_TMP: tmp, CVL_PORT: '19440', CVL_SSH: ssh}});
  assert.equal(result.status, 0, result.stderr);
  assert.equal((result.stdout.match(/^19513 .*--operation-id same-id node membership /gm) ?? []).length, 2);
  assert.equal(readFileSync(join(tmp, 'tunnels'), 'utf8'),
    '172.30.57.11 --forward 19513 19440\n172.30.57.12 --forward 19513 19440\n');
});

test('management reads retry temporary errors and leave permanent errors visible', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-management-retry-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const control = fileURLToPath(new URL('./control.sh', import.meta.url));
  const result = spawnSync('bash', ['-euc', `
    source "$CVL_CONTROL_HELPERS"
    error_code() { jq -er .code; }
    sleep() { :; }
    read_once() {
      if [[ ! -e $scratch/attempt ]]; then
        : >"$scratch/attempt"
        printf 'partial'
        printf '{"code":"unavailable","status":503}\\n' >&2
        return 7
      fi
      printf '{"ok":true}\\n'
    }
    fatal_read() {
      echo attempt >>"$scratch/fatal-attempts"
      printf '{"code":"forbidden","status":403}\\n' >&2
      return 4
    }
    retry_read read_once
    result=0
    retry_read fatal_read || result=$?
    [[ $result == 4 ]]
  `], {encoding: 'utf8', env: {...process.env, scratch: tmp, CVL_CONTROL_HELPERS: control}});
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), {ok: true});
  assert.match(result.stderr, /"code":"forbidden"/);
  assert.equal(readFileSync(join(tmp, 'fatal-attempts'), 'utf8'), 'attempt\n');
});
