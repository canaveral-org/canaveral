import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { unrun } from './results.mjs';
import { probeDevice, projectMemberHistory, requireDeviceListenerRevocation } from './client-device.mjs';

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
  const counts = {A: 9, B: 3, C: 7, D: 7, E: 9, F: 3, G: 5, H: 9, I: 4, J: 3};
  assert.equal(results.length, 59);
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
    assert.throws(() => unrun(invalid, 'no guests'), /choose all or A through J/);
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
  assert.equal((summary.match(/\| not run \|/g) ?? []).length, 58);
});

test('key retirement fails if any managed key file still holds the old key', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-key-retirement-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const key = join(tmp, 'service-secrets-wrapping-key');
  const script = fileURLToPath(new URL('./secrets-key-files.sh', import.meta.url));
  const run = (mode, input) => spawnSync('bash', [script, mode, key], {encoding: 'utf8', input});
  const previous = 'synthetic-previous-key';
  writeFileSync(key + '.offered', previous);
  const current = run('current');
  assert.equal(current.status, 0, current.stderr);
  assert.match(current.stdout, /^[0-9a-f]{64}\n$/);

  writeFileSync(key, 'synthetic-successor-key');
  assert.equal(run('retired', current.stdout).status, 1);
  rmSync(key + '.offered');
  for (const left of [key + '.key-synthetic-id', key + '.candidate-synthetic-id', join(tmp, '.tmpSynthetic')]) {
    writeFileSync(left, previous);
    const refused = run('retired', current.stdout);
    assert.equal(refused.status, 1, left);
    assert.equal(refused.stdout, '');
    assert.equal(refused.stderr, 'retired secrets key is still present\n');
    rmSync(left);
  }
  writeFileSync(join(tmp, 'other-state'), 'synthetic-state');
  writeFileSync(key, previous);
  assert.equal(run('retired', current.stdout).status, 1);
  writeFileSync(key, 'synthetic-successor-key');
  assert.equal(run('retired', current.stdout).status, 0);
  rmSync(key);
  assert.equal(run('retired', current.stdout).status, 1);
});

test('a missing matrix result marks the selected group and its checks as missing', async () => {
  const { collect, completeResults } = await import('./summary.mjs');
  const records = collect('/nonexistent/acceptance-results', ['H']);
  const results = completeResults(records, ['H']);
  assert.deepEqual(results[0], {lane: 'H', preflight: 'result artifact missing', status: 'fail'});
  assert.equal(results.length, 10);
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

test('guest diagnostics include group J failures', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-group-j-diagnostics-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const log = join(tmp, 'group-J.log');
  const unrelated = join(tmp, 'group-Z.log');
  writeFileSync(log, 'no confirmed leader during the outage\n');
  writeFileSync(unrelated, 'unrelated guest output\n');
  const diagnostics = fileURLToPath(new URL('./diagnostics.mjs', import.meta.url));
  const result = spawnSync(process.execPath, [diagnostics, log, unrelated], {encoding: 'utf8'});
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /group-J\.log\n\| no confirmed leader during the outage\n/);
  assert.doesNotMatch(result.stdout, /group-Z|unrelated guest output/);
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

test('continuous requests fail on a long gap, many failures or no answer at the end', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-requests-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const file = join(tmp, 'requests');
  const control = fileURLToPath(new URL('./control.sh', import.meta.url));
  // Four requests in a second, from 0 to 60 seconds.
  const judge = answered => {
    const lines = Array.from({length: 240}, (_, index) => `${index * 250} ${answered(index * 250) ? 1 : 0}`);
    writeFileSync(file, lines.join('\n') + '\n');
    return spawnSync('bash', ['-euc', 'source "$1"; continuous_requests "$2" 0 60000', 'bash', control, file], {encoding: 'utf8'});
  };
  const short = judge(at => at < 20_000 || at >= 23_000);
  assert.equal(short.status, 0, short.stderr);
  assert.equal(short.stdout, 'requests=240 failed=12 longest_gap_ms=3250');
  for (const answered of [() => false, at => at < 45_000, at => at >= 11_000, at => at < 20_000 || at >= 31_000, at => at % 1000 !== 0]) {
    const result = judge(answered);
    assert.equal(result.status, 1, result.stdout);
    assert.match(result.stdout, /^requests=240 failed=\d+ longest_gap_ms=\d+$/);
  }
  writeFileSync(file, '');
  assert.equal(spawnSync('bash', ['-euc', 'source "$1"; continuous_requests "$2" 0 60000', 'bash', control, file]).status, 1);
});

test('a renewal passes only after the new certificate has answered for a while', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const group = fileURLToPath(new URL('./group-F.sh', import.meta.url));
  const renew = broken => spawnSync('bash', ['-uc', `
    source "$1"
    scratch=$2 broken=$3
    wait_for() { :; }
    sleep() { :; }
    asked() { cat "$scratch/asked"; }
    echo 0 >"$scratch/asked"
    https_answer() { echo $(($(asked) + 1)) >"$scratch/asked"; if (($(asked) >= broken)); then return 1; fi; echo acceptance; }
    serial() { if (($(asked) >= 5)); then echo serial=2; else echo serial=1; fi; }
    renewal
  `, 'bash', group, tmp, String(broken)], {encoding: 'utf8'});
  const good = renew(1000);
  assert.equal(good.status, 0, good.stderr);
  assert.equal(good.stdout, 'requests=24 failures=0 certificates=2 after_renewal=20');
  assert.equal(renew(6).status, 1);
});

test('the summary names the groups that were not selected', async () => {
  const { summarize } = await import('./summary.mjs');
  assert.match(summarize([], ['B']), /nothing is known of: A, C, D, E, F, G, H, I, J\./);
  const all = [...new Set(unrun('all').map(record => record.group))];
  assert.doesNotMatch(summarize([], all), /nothing is known/);
});

test('the first reservation of a service comes from any control node, after the loss', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-reserved-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const ssh = join(tmp, 'ssh');
  writeFileSync(ssh, '#!/usr/bin/env bash\ncat "$CVL_JOURNALS/$1"\n', {mode: 0o700});
  const line = (service, timestamp, condition = 'control_replacement_reserved') =>
    JSON.stringify({timestamp, level: 'INFO', fields: {condition, service, replica: 1}}) + '\n';
  writeFileSync(join(tmp, 'one'), 'plain text\n"a string"\n' + line('high', '2026-12-30T01:00:00.900000Z')
    + line('high', '2026-12-30T01:00:05.250999Z', 'control_replacement_offered'));
  writeFileSync(join(tmp, 'two'), line('low', '2026-12-30T01:00:09.100000Z') + line('high', '2026-12-30T01:00:08.500000Z'));
  writeFileSync(join(tmp, 'three'), line('high', '2026-12-30T01:00:09.000000Z'));
  const since = Date.parse('2026-12-30T01:00:01Z');
  const first = (service, nodes = 'one two three') => spawnSync('bash', ['-uc',
    'set -o pipefail; source "$1"; first_reserved "$2" "$3"', 'bash',
    fileURLToPath(new URL('./control.sh', import.meta.url)), service, String(since)], {encoding: 'utf8',
    env: {...process.env, CVL_SSH: ssh, CVL_JOURNALS: tmp, CVL_NODES: nodes}});
  assert.equal(first('high').stdout, `${since + 7500}\n`, first('high').stderr);
  assert.equal(first('low').stdout, `${since + 8100}\n`);
  assert.equal(first('other').status, 1);
  assert.equal(first('high', 'one two').status, 1);
});

test('service names pass only with every copy, no leaked question and no public answer without internet', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-names-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  writeFileSync(join(tmp, 'nodes.tsv'), '192.0.2.4\tn1\n192.0.2.5\tn2\n');
  writeFileSync(join(tmp, 'ssh'), '#!/usr/bin/env bash\ncat >/dev/null\ncase $1 in *.4) printf "10.128.0.2\\n10.128.0.3\\n" ;; *) echo 10.128.1.2 ;; esac\n', {mode: 0o700});
  // Answers in the words of the BusyBox in the probe image.
  writeFileSync(join(tmp, 'curl'), `#!/usr/bin/env bash
url=\${!#} name=\${!#}
name=\${name##*\\?}
case "$url" in *reach\\?*) jq -er --arg name "$name" '.[$name]' <<<"$ANSWERS"; exit ;; esac
printf 'Server:\\t\\t10.128.0.1\\nAddress:\\t10.128.0.1:53\\n\\n'
answer=$(jq -er --arg name "$name" '.[$name]' <<<"$ANSWERS")
case "$answer" in
  [A-Z]*) printf "** server can't find %s: %s\\n\\n" "$name" "$answer" ;;
  *) printf 'Non-authoritative answer:\\n'; for address in $answer; do printf 'Name:\\t%s\\nAddress: %s\\n' "$name" "$address"; done ;;
esac
`, {mode: 0o700});
  const all = '10.128.1.2 10.128.0.3 10.128.0.2';
  const inside = {named: all, 'named.cvl': all, 'named.lab.cvl': all, 'missing.cvl': 'SERVFAIL',
    'named.another-project.cvl': 'NXDOMAIN', 'internal-name': 'reachable'};
  const answers = {
    opted: {...inside, 'nas.local': 'NXDOMAIN', 'one.one.one.one': '1.1.1.1 1.0.0.1', 'dns.google': '8.8.8.8 8.8.4.4',
      'public-name': 'reachable'},
    default: {...inside, 'nas.local': 'REFUSED', 'one.one.one.one': 'REFUSED', 'dns.google': 'REFUSED', 'public-name': 'closed'},
  };
  const placed = ['n1', 'n1', 'n2'].map(nodeId => ({remotePlacement: {state: 'placed', nodeId}}));
  const names = (service, changed = {}, replicaSteps = placed) => spawnSync('bash', ['-uc',
    `set -o pipefail; source "$1"; cli() { printf '%s' "$SHOWN"; }; wait_for() { shift; "$@"; }; project_name=lab; names "$2"`,
    'bash', fileURLToPath(new URL('./group-D.sh', import.meta.url)), service], {encoding: 'utf8', env: {...process.env,
    PATH: `${tmp}:${process.env.PATH}`, CVL_SSH: join(tmp, 'ssh'), CVL_TEST_TMP: tmp,
    SHOWN: JSON.stringify({id: 'service', replicaSteps}), ANSWERS: JSON.stringify({...answers[service], ...changed})}});
  for (const service of ['opted', 'default']) {
    const passed = names(service);
    assert.equal(passed.status, 0, passed.stdout + passed.stderr);
    assert.match(passed.stdout, /machines=2 named=10\.128\.0\.2,10\.128\.0\.3,10\.128\.1\.2 /);
    // A public resolver got the question.
    assert.equal(names(service, {'missing.cvl': 'NXDOMAIN'}).status, 1);
    // The copy on the other machine is missing.
    assert.equal(names(service, {named: '10.128.0.2 10.128.0.3'}).status, 1);
    assert.equal(names(service, {'internal-name': 'closed'}).status, 1);
  }
  assert.equal(names('opted', {'one.one.one.one': 'SERVFAIL'}).status, 1);
  assert.equal(names('default', {'dns.google': '8.8.8.8 8.8.4.4'}).status, 1);
  assert.equal(names('default', {'public-name': 'reachable'}).status, 1);
  assert.equal(names('opted', {}, placed.slice(0, 2)).status, 1, 'copies on one machine prove too little');
});

test('HTTPS host loss requires four visits per second to each survivor and automatic fallback', async () => {
  const {lossEvidence, returnEvidence} = await import('./https-recovery.mjs');
  const addresses = ['192.0.2.14', '192.0.2.15', '192.0.2.16'];
  const [lost, first, second] = addresses;
  const from = 1000;
  const to = from + 130_000;
  const response = (visitor, at, answeredBy) => ({
    visitor, at, ms: 20, answeredBy, ok: answeredBy !== null, errors: ['no HTTPS page'],
  });
  const healthy = [];
  for (let at = from; at < to; at += 250) {
    healthy.push(response('any', at, first), response(first, at, first),
      response(second, at, second), response(lost, at, null));
  }
  const result = lossEvidence(healthy, addresses, lost, from, from, to);
  assert.equal(result.passed, true);
  assert.equal(result.alternateMs, 20);
  assert.equal(result.visitors[first].requests, 520);
  assert.equal(result.visitors[second].longestGapMs, 250);
  assert.equal(result.visitors[lost].failed, 520);
  const sparse = healthy.filter(row => row.visitor !== second || row.at % 500 === 0);
  assert.equal(lossEvidence(sparse, addresses, lost, from, from, to).passed, false);
  assert.equal(lossEvidence(healthy.filter(row => row.visitor !== 'any'), addresses, lost, from, from, to).passed, false);
  assert.equal(lossEvidence([...healthy, response(lost, from, lost)], addresses, lost, from, from, to).passed, false);
  assert.equal(lossEvidence([...healthy, response('any', from, lost)], addresses, lost, from, from, to).passed, false);
  assert.equal(lossEvidence(healthy, addresses, lost, from, from, to - 1).passed, false);
  // The power cut takes time. An answer of the lost host before its end counts for nobody.
  const cut = from + 1000;
  const cutting = [response(lost, from + 200, lost), response('any', from + 200, lost)];
  for (let at = from; at < to + 1000; at += 250) {
    cutting.push(response('any', at, first), response(first, at, first), response(second, at, second));
    if (at >= cut) cutting.push(response(lost, at, null));
  }
  assert.equal(lossEvidence(cutting, addresses, lost, from, cut, to + 1000).passed, true);
  // An app that still fails now and then at the end has not settled.
  const flaky = healthy.map(row => row.visitor === first && row.at === to - 1000 ? response(first, row.at, null) : row);
  assert.equal(lossEvidence(flaky, addresses, lost, from, from, to).passed, false);
  assert.equal(returnEvidence(healthy, addresses, lost, from, to).passed, true);
  const broken = healthy.map(row => row.visitor === second && row.at % 1000 === 0 ? response(second, row.at, null) : row);
  assert.equal(returnEvidence(broken, addresses, lost, from, to).passed, false);
});

test('device probe sends the same proof to each voter and distinguishes a refusal from an upgrade', async t => {
  const calls = [];
  const authority = '127.0.0.1:19440';
  let removed = false;
  const server = createServer();
  server.on('upgrade', (request, socket) => {
    calls.push({
      path: request.url,
      proof: request.headers['canaveral-client-device'],
      authority: request.headers.host,
      protocol: request.headers['sec-websocket-protocol'],
    });
    if (!removed) {
      socket.end('HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n');
    } else {
      const problem = JSON.stringify({code: 'client_device_revoked'});
      socket.end('HTTP/1.1 401 Unauthorized\r\nContent-Length: ' + Buffer.byteLength(problem) +
        '\r\nConnection: close\r\n\r\n' + problem);
    }
  });
  server.listen(0, '127.0.0.1');
  t.after(() => server.close());
  await once(server, 'listening');
  const {port} = server.address();
  const proof = 'fixture-id fixture-proof';
  const voters = ['/voter/1', '/voter/2', '/voter/3'];
  const probe = path => probeDevice(port, authority, path, 'Bearer fixture-session', proof);
  assert.deepEqual(await Promise.all(voters.map(probe)), Array(3).fill({status: 101}));
  removed = true;
  assert.deepEqual(await Promise.all(voters.map(probe)), Array(3).fill({status: 401, code: 'client_device_revoked'}));
  assert.deepEqual(calls.map(call => call.path).sort(), [...voters, ...voters].sort().map(path => '/api/v1' + path));
  assert.ok(calls.every(call => call.proof === proof && call.authority === authority &&
    call.protocol === 'canaveral.connect.device.v1'));
});

test('ordinary project history requires a refusal and a nonempty personal page with only that account', async t => {
  const account = '00000000-0000-0000-0000-000000000001';
  const other = '00000000-0000-0000-0000-000000000002';
  const row = id => ({principal: {kind: 'account', id}});
  let projectStatus = 404;
  let pages = [[], [row(account), row(account)]];
  const server = createServer((request, response) => {
    response.setHeader('content-type', 'application/json');
    if (request.url.endsWith('/mine')) {
      response.end(JSON.stringify({items: pages.shift()}));
    } else {
      response.statusCode = projectStatus;
      response.end(JSON.stringify({code: projectStatus === 404 ? 'not_found' : null}));
    }
  });
  server.listen(0, '127.0.0.1');
  t.after(() => server.close());
  await once(server, 'listening');
  const {port} = server.address();
  const check = () => projectMemberHistory(port, '/client-connections', 'Bearer fixture-session', account);
  assert.deepEqual(await check(), {projectStatus: 404, personalRows: 2});

  pages = [[row(account), row(other)]];
  await assert.rejects(check, /only rows for the signed-in project member/);

  projectStatus = 200;
  await assert.rejects(check, /must be refused full project history/);
});

test('device listener diagnostics show the refusal with credential values removed', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-device-listener-test-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const log = join(tmp, 'device-listener.log');
  writeFileSync(log, 'client_device_revoked\ncredential: fixture-value\n');
  const tool = fileURLToPath(new URL('./diagnostics.mjs', import.meta.url));
  const result = spawnSync(process.execPath, [tool, log], {encoding: 'utf8'});
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /[|] client_device_revoked/);
  assert.doesNotMatch(result.stdout, /fixture-value/);
});

test('device listener evidence rejects a client that died for a different reason', async t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-device-revocation-log-test-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const log = join(tmp, 'device-listener.log');
  const revoked = '{"code":"client_device_revoked"}\n';
  writeFileSync(log, revoked + '{"code":"network_error","title":"client_device_revoked"}\n');
  await assert.rejects(requireDeviceListenerRevocation(log, 0), /did not report client_device_revoked/);

  writeFileSync(log, '{"event":"waiting","problem":{"code":"unavailable"}}\n' + revoked);
  await requireDeviceListenerRevocation(log, 0);
});

test('the installed renewal branch selects group J by itself', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-group-j-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const output = join(tmp, 'workflow-output');
  const workflow = readFileSync(new URL('../../../.github/workflows/acceptance.yaml', import.meta.url), 'utf8');
  const selection = workflow.match(/- id: selection\n[\s\S]*?        run: \|\n([\s\S]*?)\n      - if:/);
  assert.ok(selection);
  const run = spawnSync('bash', ['-euc', selection[1]], {
    encoding: 'utf8',
    env: {...process.env, BRANCH: 'acceptance/default-renewal-j', REQUESTED: '', GITHUB_OUTPUT: output},
  });
  assert.equal(run.status, 0, run.stderr);
  assert.equal(readFileSync(output, 'utf8'), 'groups=["J"]\nbinaries=true\n');
});

test('installed renewal requires automatic mode without an explicit setting or pin', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-default-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  writeFileSync(join(tmp, 'nodes.tsv'), 'seed leader\nfirst voter-1\nsecond voter-2\n');
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync('bash', ['-euc', `
    set -o pipefail
    source "$1"
    CVL_TEST_TMP=$2 CVL_SSH=fixture_ssh
    opted_in=0 pinned=null mode=enabled
    settled_control_term() { printf '%s\n' '["leader",5]'; }
    fixture_ssh() {
      local node=$1
      shift
      if [[ $* == *Environment* ]]; then
        if ((opted_in)) && [[ $node == second ]]; then
          printf '%s\n' 'CANAVERAL_CORE_ORDINARY_RENEWAL=true'
        fi
      else
        jq -cn --arg mode "$mode" --argjson pin "$pinned" '
          {raftLeader:{nodeId:"leader"},leaderRenewal:$mode,renewalRosterPin:$pin}'
      fi
    }
    renewal_default_ready
    opted_in=1
    if renewal_default_ready; then exit 1; fi
    opted_in=0 pinned='{"revision":5}'
    if renewal_default_ready; then exit 1; fi
    pinned=null mode=waiting_for_voters
    if renewal_default_ready; then exit 1; fi
  `, 'bash', renewal, tmp], {encoding: 'utf8'});
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'voters=3 renewal=enabled explicit_setting=absent pinned_roster=absent');
});

test('installed renewal requires the same task and the same page marker', () => {
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync('bash', ['-euc', `
    set -o pipefail
    source "$1"
    renewal_task() { printf '%s\n' "$task"; }
    visit() { printf '%s\n' "$marker"; }
    task='canaveral copy-a 17' marker=first
    renewal_task_unchanged guest 'canaveral copy-a 17'
    renewal_page first
    task='canaveral copy-a 23'
    if renewal_task_unchanged guest 'canaveral copy-a 17'; then exit 1; fi
    marker=second
    if renewal_page first; then exit 1; fi
  `, 'bash', renewal], {encoding: 'utf8'});
  assert.equal(result.status, 0, result.stderr);
});

test('installed renewal retries unreadable tasks but fails immediately on a replacement', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-task-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync('bash', ['-euc', `
    source "$1"
    counter=$2/reads
    renewal_task() {
      local reads
      reads=$(cat "$counter")
      printf '%s\\n' "$((reads + 1))" >"$counter"
      ((reads >= unreadable)) || return 1
      printf '%s\\n' "$task"
    }
    sleep() { :; }
    printf '0\\n' >"$counter"
    unreadable=2 task='canaveral copy-a 17'
    renewal_task_unchanged guest 'canaveral copy-a 17'
    [[ $(cat "$counter") == 3 ]]
    printf '0\\n' >"$counter"
    unreadable=0 task='canaveral copy-a 23'
    if renewal_task_unchanged guest 'canaveral copy-a 17'; then exit 1; fi
    [[ $(cat "$counter") == 1 ]]
    printf '0\\n' >"$counter"
    unreadable=4
    if renewal_task_unchanged guest 'canaveral copy-a 17'; then exit 1; fi
    [[ $(cat "$counter") == 3 ]]
  `, 'bash', renewal, tmp], {encoding: 'utf8'});
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stderr, /original task no longer running on guest/);
  assert.match(result.stderr, /could not read running tasks on guest after 3 attempts/);
});

test('installed renewal samples the app in its task network and records tunnel failures', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-visitors-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync('bash', ['-euc', `
    source "$1"
    scratch=$2 CVL_SSH=fixture_ssh
    timeout() { [[ $1 == 5 ]]; shift; "$@"; }
    fixture_ssh() {
      [[ $* == 'host sudo -n nsenter --net=/proc/17/ns/net curl --silent --fail --max-time 3 http://127.0.0.1:8080/' ]] || return 1
      printf '%s\\n' "$reply"
    }
    reply=original
    renewal_app_page host 17 original
    if renewal_app_page host 23 original; then exit 1; fi
    reply=replaced
    if renewal_app_page host 17 original; then exit 1; fi
    now_ms() { cat "$scratch/time"; }
    curl() {
      touch "$scratch/stop"
      printf '5000\\n' >"$scratch/time"
      printf 000
      return 28
    }
    sleep() { :; }
    printf '2000\\n' >"$scratch/time"
    renewal_requests original "$scratch/stop"
  `, 'bash', renewal, tmp], {encoding: 'utf8'});
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, '2000 0 3000 28 000\n');
});

test('installed renewal projects the survivor journal without request data', t => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-journal-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const timestamp = '2026-12-30T08:13:27.350Z';
  writeFileSync(join(tmp, 'journal'), [
    {timestamp, fields: {message: 'api request', status: 503, authorization: 'private value'}},
    {timestamp, fields: {message: 'api request', status: 101}},
    {timestamp, fields: {condition: 'client_connection_closed', cause: 'unavailable', milliseconds: 2150}},
    {timestamp, target: 'openraft::raft', fields: {message: 'elected leader', term: 4}},
    {timestamp, fields: {message: 'private response body'}},
  ].map(row => JSON.stringify(row)).join('\n') + '\n');
  const result = spawnSync('bash', ['-euc', `
    set -o pipefail
    source "$1"
    scratch=$2 CVL_SSH=fixture_ssh
    timeout() { [[ $1 == 12 ]]; shift; "$@"; }
    fixture_ssh() {
      [[ $* == 'voter sudo -n journalctl -u canaveral-core.service --no-pager -o cat --since @2 --until @170' ]] || return 1
      cat "$scratch/journal"
    }
    renewal_trace_journal voter 2000 169000
  `, 'bash', renewal, tmp], {encoding: 'utf8'});
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(result.stdout.trim().split('\n').map(line => JSON.parse(line)), [
    {time: timestamp, voter: 'voter', event: 'api_request_refused', status: 503},
    {time: timestamp, voter: 'voter', event: 'client_connection_closed', cause: 'unavailable', duration_ms: 2150},
    {time: timestamp, voter: 'voter', event: 'raft_leadership', term: 4},
  ]);
});

function runRenewalOutage(t, {role = 'leader', terms, failedRecovery = false, recoverySpikes = false,
  failedDirect = false, voters = ['a', 'b', 'c'], defaultReady = true} = {}) {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-outage-'));
  t.after(() => rmSync(tmp, {recursive: true, force: true}));
  const control = fileURLToPath(new URL('./control.sh', import.meta.url));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const power = join(tmp, 'power');
  writeFileSync(power, `#!/usr/bin/env bash
printf '%s %s\\n' "$1" "$2" >>"$CVL_TEST_TMP/events"
if [[ $1 == off ]]; then printf '2000\\n' >"$CVL_TEST_TMP/time"; fi
`);
  writeFileSync(join(tmp, 'events'), '');
  writeFileSync(join(tmp, 'time'), '1000\n');
  writeFileSync(join(tmp, 'nodes.tsv'), 'first a\nsecond b\nthird c\n');
  writeFileSync(join(tmp, 'terms'), (terms ?? [['a', 5], ['a', 5]]).map(term => JSON.stringify(term)).join('\n') + '\n');
  writeFileSync(join(tmp, 'roster'), JSON.stringify({current: {voterSets: [voters]}, pending: null}));
  const samples = [], direct = [];
  for (let at = 1000; at <= 169000; at += 250) {
    const failed = at >= 152000 && (failedRecovery || (recoverySpikes && at % 500 === 0));
    samples.push(`${at} ${failed ? '0 3000 28 000' : '1 30 0 200'}`);
    if (at % 1000 === 0) direct.push(`${at} ${failedDirect && at === 3000 ? 0 : 1}`);
  }
  writeFileSync(join(tmp, 'samples'), samples.join('\n') + '\n');
  writeFileSync(join(tmp, 'direct'), direct.join('\n') + '\n');
  writeFileSync(join(tmp, 'renewal-trace.log'), '');
  const result = spawnSync('bash', ['-euc', `
    set -o pipefail
    source "$1"
    source "$2"
    export CVL_TEST_TMP=$3
    scratch=$3 CVL_POWER=$4 CVL_SSH=fixture_ssh app_start= org=lab
    record_voter_probes=()
    settled_control_term() {
      local term
      read -r term <"$scratch/terms" || return 1
      sed '1d' "$scratch/terms" >"$scratch/rest"
      mv "$scratch/rest" "$scratch/terms"
      printf '%s\\n' "$term"
    }
    use_control() { printf 'tunnel %s\\n' "$1" >>"$scratch/events"; }
    connect() { :; }
    renewal_page() { :; }
    now_ms() { cat "$scratch/time"; }
    sleep() { printf '152000\\n' >"$scratch/time"; }
    fixture_samples() {
      cat "$scratch/$1"
      touch "$scratch/$1-ready"
      while [[ ! -e $2 ]]; do /bin/sleep .01; done
    }
    renewal_requests() { fixture_samples samples "$2"; }
    renewal_direct_requests() { fixture_samples direct "$4"; }
    renewal_trace_journal() { :; }
    wait_for() { shift; "$@"; }
    renewal_service() { :; }
    replicas_ready() { :; }
    control_report() { printf '%s\\n' '{"status":"known","nodeId":"c","term":7}'; }
    renewal_task_unchanged() { :; }
    fixture_ssh() { :; }
    wait_for_control() {
      local attempt
      if [[ $1 == 20 ]]; then
        printf 'choose after settling\\n' >>"$scratch/events"
        return
      fi
      for ((attempt=0; attempt<100; attempt++)); do
        if [[ -f $scratch/samples-ready && -f $scratch/direct-ready ]] &&
          [[ $(grep -c reported_ms "$scratch/renewal-trace.log") == 2 ]]; then break; fi
        /bin/sleep .01
      done
      kill -0 "$record_visitor" "$record_direct_visitor" || return 1
      printf 'settled\\n' >>"$scratch/events"
      printf '169000\\n' >"$scratch/time"
    }
    api() {
      if [[ $1 == --operation-id && $* == *' project --organisation lab create '* ]]; then
        printf 'write\\n' >>"$scratch/events"
        return
      fi
      [[ $* == '--output json node control-set' ]] || return 1
      printf 'roster\\n' >>"$scratch/events"
      cat "$scratch/roster"
    }
    default_ready=$6
    renewal_default_ready() {
      printf 'default\\n' >>"$scratch/events"
      [[ $default_ready == yes ]]
    }
    renewal_during_control_outage "$5" host task marker
  `, 'bash', control, renewal, tmp, power, role, defaultReady ? 'yes' : 'no'],
  {encoding: 'utf8', timeout: 5000});
  return {...result, events: readFileSync(join(tmp, 'events'), 'utf8').trim().split('\n'),
    trace: readFileSync(join(tmp, 'renewal-trace.log'), 'utf8')};
}

test('installed renewal rechecks the cut target when leadership changes', t => {
  const terms = [['a', 5], ['b', 6], ['b', 6], ['b', 6]];
  const follower = runRenewalOutage(t, {role: 'follower', terms});
  assert.equal(follower.status, 0, follower.stderr);
  assert.deepEqual(follower.events, ['choose after settling', 'tunnel first', 'choose after settling', 'tunnel second',
    'off 1', 'write', 'on 1', 'settled', 'roster', 'default']);
  const leader = runRenewalOutage(t, {role: 'leader', terms});
  assert.equal(leader.status, 0, leader.stderr);
  assert.deepEqual(leader.events, ['choose after settling', 'tunnel second', 'choose after settling', 'tunnel first',
    'off 2', 'write', 'on 2', 'settled', 'roster', 'default']);
  assert.match(leader.stdout, /control_term_before=6 control_term_during=7/);
  assert.match(leader.trace, /cut_unix_ms=2000 target=second tunnel_voter=first leader_before=b term_before=6/);
  assert.match(leader.trace, /first_write_accepted_ms=0/);
  assert.match(leader.trace, /voter=first reported_ms=\d+ .*"term":7/);
  assert.match(leader.trace, /voter=third reported_ms=\d+ .*"term":7/);
  const moving = runRenewalOutage(t, {terms: [['a', 1], ['a', 2], ['a', 2], ['b', 3], ['b', 3], ['a', 4]]});
  assert.equal(moving.status, 1, moving.stderr);
  assert.deepEqual(moving.events, ['choose after settling', 'tunnel second',
    'choose after settling', 'tunnel second', 'choose after settling', 'tunnel first']);
  assert.match(moving.stderr, /could not confirm a stable leader to cut after three attempts/);
});

test('installed renewal measures HTTP through recovery and rechecks the voters', t => {
  const outage = runRenewalOutage(t, {failedRecovery: true});
  assert.equal(outage.status, 1, outage.stderr);
  assert.deepEqual(outage.events.slice(-3), ['settled', 'roster', 'default']);
  assert.match(outage.stderr, /HTTP continuity failed during the power cut or recovery/);
  assert.match(outage.stdout, /powered_off_ms=150000 observed_ms=168000/);
  assert.match(outage.trace, /tunnel_voter=second sample_start_ms=150000 duration_ms=3000 curl_exit=28 http=000/);
  const recovery = runRenewalOutage(t, {recoverySpikes: true});
  assert.equal(recovery.status, 1, recovery.stderr);
  assert.match(recovery.stderr, /tunnel HTTP failed its recovery limit/);
  assert.doesNotMatch(recovery.stderr, /HTTP continuity failed during the power cut or recovery|tunnel HTTP failed its outage limit/);
  const direct = runRenewalOutage(t, {failedDirect: true});
  assert.equal(direct.status, 1, direct.stderr);
  assert.match(direct.stderr, /direct HTTP on the container host failed its continuity limit/);
  assert.match(direct.stdout, /tunnel_total requests=673 failed=0.*direct_app requests=169 failed=1/);
  const missing = runRenewalOutage(t, {voters: ['a', 'b']});
  assert.equal(missing.status, 1, missing.stderr);
  assert.match(missing.stderr, /did not report all three expected voters/);
  const noRenewal = runRenewalOutage(t, {defaultReady: false});
  assert.equal(noRenewal.status, 1, noRenewal.stderr);
  assert.match(noRenewal.stderr, /default ordinary renewal was not ready/);
});
