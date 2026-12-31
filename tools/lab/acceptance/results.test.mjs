import assert from 'node:assert/strict';
import { execFile, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

import {
  probeDevice,
  projectMemberHistory,
  requireDeviceListenerRevocation,
} from './client-device.mjs';
import { cliRefusal } from './diagnostics.mjs';
import { addressMoveEvidence } from './https-recovery.mjs';
import { unrun } from './results.mjs';

test('disk inspection separates matches, read errors and a vanished file', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-disk-scan-test-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const data = join(tmp, 'data');
  const bin = join(tmp, 'bin');
  mkdirSync(data);
  mkdirSync(bin);
  const fixture = 'synthetic-fixture-value';
  const path = join(data, 'matching-file');
  writeFileSync(path, fixture);
  writeFileSync(
    join(bin, 'grep'),
    `#!/usr/bin/env bash
file=\${!#}
case "$file" in
  */vanished) rm -f -- "$file"; printf 'attempt\\n' >>"$CVL_TEST_ATTEMPTS"; exit 2 ;;
  */bad|*/netns) exit 2 ;;
esac
exec /usr/bin/grep "$@"
`,
    { mode: 0o700 },
  );
  writeFileSync(
    join(bin, 'stat'),
    `#!/usr/bin/env bash
case "\${!#}" in
  */namespace/netns) echo nsfs ;;
  *) echo ext4 ;;
esac
`,
    { mode: 0o700 },
  );
  let script = readFileSync(new URL('./scan-disk.sh', import.meta.url), 'utf8').replace(
    '/dev/shm/cvl-disk-scan.XXXXXXXX',
    '"$TMPDIR"/cvl-disk-scan.XXXXXXXX',
  );
  if (process.platform === 'darwin') {
    script = script.replace(' -ignore_readdir_race', '');
  }
  const attempts = join(tmp, 'attempts');
  const run = () =>
    spawnSync('bash', ['-c', script, 'bash', data], {
      encoding: 'utf8',
      input: `${fixture}\n`,
      env: {
        ...process.env,
        TMPDIR: tmp,
        CVL_TEST_ATTEMPTS: attempts,
        PATH: `${bin}:${process.env.PATH}`,
      },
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
  const counts = { A: 9, B: 3, C: 7, D: 5, E: 9, F: 3, G: 5, H: 9, I: 4, J: 3, K: 8, L: 11, M: 4 };
  assert.equal(results.length, 80);
  assert.equal(
    new Set(results.map(({ group, check }) => `${group}:${check}`)).size,
    results.length,
  );
  for (const [group, count] of Object.entries(counts)) {
    const selected = unrun(group, 'no guests');
    assert.equal(selected.length, count);
    assert.deepEqual(
      selected,
      results.filter((result) => result.group === group),
    );
  }
  assert.ok(
    results.every((result) => result.status === 'not run' && result.reason === 'no guests'),
  );
});

test('three-node inventory rejects unsupported group names', () => {
  for (const invalid of ['', 'a', 'ABC', 'constructor', '../lab']) {
    assert.throws(() => unrun(invalid, 'no guests'), /choose all or A through M/);
  }
});

test('stack release measurements require traffic and three ready copies throughout', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-stack-release-test-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const script = fileURLToPath(new URL('./group-L.sh', import.meta.url));
  const measure = (phase, visits, readiness) => {
    writeFileSync(join(tmp, 'release-visits'), visits);
    writeFileSync(join(tmp, 'release-ready'), readiness);
    return spawnSync(
      'bash',
      ['-ec', 'scratch=$1; source "$2"; release_measurements "$3"', 'bash', tmp, script, phase],
      { encoding: 'utf8' },
    );
  };
  const traffic = 'v1\nv2\nv2\n';
  const readiness = '3\n3\n3\n';
  const clean = measure('update', traffic, readiness);
  assert.equal(clean.status, 0, clean.stderr);
  assert.match(
    clean.stdout,
    /requests=3 v1=1 v2=2 failed=0 ready_samples=3 min_ready=3 unreadable=0/,
  );
  assert.equal(measure('update', `${traffic}failed\n`, readiness).status, 1);
  assert.equal(measure('update', `${traffic}unexpected\n`, readiness).status, 1);
  assert.equal(measure('update', traffic, `${readiness}2\n`).status, 1);
  assert.equal(measure('update', traffic, `${readiness}unavailable\n`).status, 1);
  assert.equal(measure('update', '', readiness).status, 1);
  assert.equal(measure('broken', traffic, readiness).status, 1);
  assert.equal(measure('broken', 'v2\nv2\nv2\n', readiness).status, 0);
});

test('release node list reports a refusal, a timeout and an incomplete page without retries', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-release-node-list-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const script = fileURLToPath(new URL('./group-L.sh', import.meta.url));
  const client = join(tmp, 'cli');
  const attempts = join(tmp, 'attempts');
  writeFileSync(
    client,
    `#!/usr/bin/env bash
printf '%s\\n' "$mode" >>"$attempts"
case "$mode" in
  refused)
    printf 'synthetic diagnostic\\n%s\\n' '{"code":"forbidden","status":403,"title":"secret-token at 192.0.2.1"}' >&2
    exit 3 ;;
  timeout) exec sleep 3 ;;
  five) printf '%s\\n' '{"items":[{},{},{},{},{"id":"secret-token"}]}' ;;
esac
`,
    { mode: 0o700 },
  );
  const probe = (mode, deadline = '5') => {
    const run = spawnSync(
      'bash',
      ['-ec', 'scratch=$1; source "$2"; witness_api_probe "$3"', 'bash', tmp, script, deadline],
      {
        encoding: 'utf8',
        env: {
          ...process.env,
          attempts,
          mode,
          CVL_CLI: client,
          CVL_PORT: '1',
          CVL_SESSION: 'unused',
        },
      },
    );
    assert.equal(run.status, 0, run.stderr || run.stdout);
    assert.doesNotMatch(
      run.stdout + run.stderr,
      /secret-token|192[.]0[.]2[.]1|synthetic diagnostic/,
    );
    const [result, at, elapsed, ...problem] = run.stdout.trim().split(' ');
    assert.equal(result, 'fail');
    assert.match(at, /^[0-9]{13}$/);
    assert.match(elapsed, /^[0-9]+$/);
    return problem.join(' ');
  };
  assert.equal(probe('refused'), '3 - forbidden 403');
  assert.equal(probe('timeout', '.5'), '124 - probe_timeout -');
  assert.equal(probe('five'), '0 5 unexpected_node_count 200');
  assert.equal(readFileSync(attempts, 'utf8'), 'refused\ntimeout\nfive\n');
});

test('release leader samples report guest slots and timestamps for observed changes', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-release-leaders-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const script = fileURLToPath(new URL('./group-L.sh', import.meta.url));
  const first = '00000000-0000-0000-0000-000000000001';
  const second = '00000000-0000-0000-0000-000000000002';
  writeFileSync(join(tmp, 'nodes.tsv'), `192.0.2.1 ${first}\n192.0.2.2 ${second}\n`);
  const ssh = join(tmp, 'ssh');
  writeFileSync(
    ssh,
    `#!/usr/bin/env bash
date +%s
cat "$scratch/report"
`,
    { mode: 0o700 },
  );
  const sample = (nodeId, term) =>
    JSON.stringify({
      reportedAt: Math.floor(Date.now() / 1000),
      raftLeader: { status: 'known', nodeId, term },
    });
  writeFileSync(join(tmp, 'before'), sample(first, 9));
  writeFileSync(join(tmp, 'after'), sample(second, 10));
  const run = spawnSync(
    'bash',
    [
      '-ec',
      `
    export scratch=$1 CVL_TEST_TMP=$1 CVL_SSH=$1/ssh
    source "$2"
    cp "$scratch/before" "$scratch/report"
    state=$(witness_leader_state 192.0.2.1)
    witness_leader_event start "$state"
    sleep() {
      if [[ -e $scratch/changed ]]; then
        touch "$scratch/stop-witness"
      else
        cp "$scratch/after" "$scratch/report"
        touch "$scratch/changed"
      fi
    }
    witness_leaders 192.0.2.1 "$state"
  `,
      'bash',
      tmp,
      script,
    ],
    { encoding: 'utf8' },
  );
  assert.equal(run.status, 0, run.stderr || run.stdout);
  const events = run.stdout.trim().split('\n');
  assert.equal(events.length, 3, run.stdout);
  assert.match(events[0], /^leader_start\(at_ms=[0-9]{13},state=known,node=guest-1,term=9\)$/);
  assert.match(events[1], /^leader_change\(at_ms=[0-9]{13},state=known,node=guest-2,term=10\)$/);
  assert.match(events[2], /^leader_end\(at_ms=[0-9]{13},state=known,node=guest-2,term=10\)$/);
});

test('release continuity requires successful samples from the second app, API and six daemons', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-release-continuity-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const script = fileURLToPath(new URL('./group-L.sh', import.meta.url));
  const baseline = '123\n234\n345\n456\n567\n678';
  const measure = (visits, control, daemons, ending = baseline) => {
    writeFileSync(join(tmp, 'witness-visits'), visits);
    writeFileSync(join(tmp, 'witness-api'), control);
    writeFileSync(join(tmp, 'witness-daemons'), daemons);
    writeFileSync(
      join(tmp, 'witness-leaders'),
      'leader_start(at_ms=1000,state=known,node=guest-1,term=3)\n' +
        'leader_change(at_ms=1200,state=known,node=guest-2,term=4)\n' +
        'leader_end(at_ms=1500,state=known,node=guest-2,term=4)\n',
    );
    return spawnSync(
      'bash',
      [
        '-ec',
        `
      scratch=$1
      source "$2"
      daemon_baseline=$3
      witness_daemon_starts() { printf '%s\\n' "$witness_end"; }
      witness_end=$4
      witness_measurement
    `,
        'bash',
        tmp,
        script,
        baseline,
        ending,
      ],
      { encoding: 'utf8' },
    );
  };
  const clean = 'ok\nok\nok\n';
  const failed = `${clean}fail\n`;
  const control = 'ok 1000 17 0 6 - 200\nok 1100 33 0 6 - 200\nok 1300 21 0 6 - 200\n';
  const healthy = measure(clean, control, clean);
  assert.equal(healthy.status, 0, healthy.stderr || healthy.stdout);
  assert.match(
    healthy.stdout,
    /other_app_requests=3 failed=0 api_requests=3 api_failed=0 daemon_samples=3 daemon_sample_failures=0 daemons_unchanged=6/,
  );
  assert.match(healthy.stdout, /slowest_api_ms=33 slowest_api_at_ms=1100/);
  assert.match(healthy.stdout, /leader_start.*leader_change.*leader_end/);
  assert.equal(measure(failed, control, clean).status, 1);
  const apiFailure = measure(clean, `${control}fail 1190 25 7 - unavailable 503\n`, clean);
  assert.equal(apiFailure.status, 1);
  assert.match(
    apiFailure.stdout,
    /api_failure\(at_ms=1190,elapsed_ms=25,exit=7,items=-,code=unavailable,http_status=503\)/,
  );
  assert.equal(measure(clean, control, failed).status, 1);
  assert.equal(measure(clean, control, clean, baseline.replace('678', '789')).status, 1);
  assert.equal(measure(clean, control, 'ok\n').status, 1);
});

test('a release leader change counts only when another node leads in a later term', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-release-new-leader-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const script = fileURLToPath(new URL('./group-L.sh', import.meta.url));
  writeFileSync(join(tmp, 'nodes.tsv'), 'first a\nsecond b\nthird c\nfourth d\nfifth e\nsixth f\n');
  // The fake cluster elects NEXT once the leader LED has stopped. The API
  // answers only through a running voter.
  const replace = (
    led,
    next,
    { stop = 0, result = 'installed', ends = 'off', last = next, off = 'inactive' } = {},
  ) => {
    for (const name of ['stopped', 'restarted', 'ended', 'restart-probes-ended']) {
      rmSync(join(tmp, name), { force: true });
    }
    writeFileSync(join(tmp, 'events'), '');
    const run = spawnSync(
      'bash',
      [
        '-uc',
        `
      source "$1"
      export CVL_TEST_TMP=$2
      scratch=$2 CVL_SSH=fixture_ssh CVL_CLI=fixture_cli CVL_PORT=1 CVL_SESSION=x org=o project=p scenario_children=() api_voter=first
      event() { printf '%s\n' "$*" >>"$scratch/events"; }
      timeout() { shift; "$@"; }
      sleep() { /bin/sleep .01; }
      wait_for() { local n; shift; for n in 1 2 3; do if "$@"; then return; fi; done; return 1; }
      use_control() { api_voter=$1; event "api $1"; }
      fixture_ssh() {
        case "$5" in
          show) if [[ -e $scratch/stopped && ! -e $scratch/restarted ]]; then echo "$FAKE_OFF"; else echo active; fi ;;
          stop) event "$1 stop"; touch "$scratch/stopped"; return "$FAKE_STOP" ;;
          start) event "$1 start"; touch "$scratch/restarted" ;;
        esac
      }
      release_state() {
        [[ $api_voter != "$FAKE_OLD" || ! -e $scratch/stopped || -e $scratch/restarted ]] || return 1
        if [[ $FAKE_ENDS == off && -e $scratch/stopped || -e $scratch/restarted ]]; then echo "$FAKE_RESULT"; else echo installing; fi
      }
      fixture_cli() {
        local state
        state=$(release_state) || return 1
        if [[ $state != installing ]]; then event "release $state"; touch "$scratch/ended"; fi
        printf '[{"number":5,"result":{"state":"%s"}}]\n' "$state"
      }
      witness_leader_state() {
        if [[ -e $scratch/ended ]]; then echo "$FAKE_LAST"
        elif [[ -e $scratch/stopped ]]; then event "report $1"; echo "$FAKE_NEXT"
        else echo "$FAKE_LED"; fi
      }
      witness_daemon_starts() {
        local n
        for n in 1 2 3 4 5 6; do
          if [[ -e $scratch/stopped && $FAKE_LED == *guest-$n* ]]; then echo 99; else echo "$n"; fi
        done
      }
      witness_api_probe() { printf 'ok\n'; }
      release_started() { :; }
      release_steps_remaining() { echo 1; }
      release_cli() { echo '{"complete":true,"release":{"number":5,"result":{"state":"installed"}}}'; }
      release_replace_leader first
    `,
        'bash',
        script,
        tmp,
      ],
      {
        encoding: 'utf8',
        timeout: 20_000,
        env: {
          ...process.env,
          FAKE_LED: led,
          FAKE_NEXT: next,
          FAKE_LAST: last,
          FAKE_RESULT: result,
          FAKE_ENDS: ends,
          FAKE_OFF: off,
          FAKE_STOP: String(stop),
          FAKE_OLD: { 1: 'first', 2: 'second', 3: 'third' }[led.match(/guest-(\d)/)[1]],
        },
      },
    );
    return {
      ...run,
      events: [...new Set(readFileSync(join(tmp, 'events'), 'utf8').trim().split('\n'))],
    };
  };
  const first = replace('known guest-1 4', 'known guest-2 5');
  assert.equal(first.status, 0, first.stderr);
  assert.match(
    first.stdout,
    /stopped_leader=guest-1 previous_term=4 .*release_result=installed old_leader_off_at_end=1/,
  );
  assert.match(
    first.stdout,
    /leader_after_stop\(.*node=guest-2,term=5\)\nleader_at_release_end\(.*node=guest-2,term=5\)/,
  );
  assert.deepEqual(first.events, [
    'api second',
    'first stop',
    'report second',
    'release installed',
    'first start',
  ]);
  const second = replace('known guest-2 4', 'known guest-3 5');
  assert.equal(second.status, 0, second.stderr);
  assert.deepEqual(second.events, [
    'api first',
    'second stop',
    'report first',
    'release installed',
    'second start',
  ]);
  const failures = {
    'the same leader': ['known guest-1 5'],
    'an old term': ['known guest-2 4'],
    'an unknown leader': ['unknown - -'],
    'no report': ['unavailable - -'],
    'a stop that timed out': ['known guest-2 5', { stop: 124 }],
    'a release that ends only after the old leader is back': ['known guest-2 5', { ends: 'on' }],
    'a release that stopped': ['known guest-2 5', { result: 'stopped' }],
    'the old leader at the end': ['known guest-2 5', { last: 'known guest-1 6' }],
    'no leader at the end': ['known guest-2 5', { last: 'unknown - -' }],
    'an old leader that came back by itself': ['known guest-2 5', { off: 'active' }],
    'an old leader that cannot be read': ['known guest-2 5', { off: '' }],
  };
  for (const [reason, [next, options]] of Object.entries(failures)) {
    const run = replace('known guest-1 4', next, options);
    assert.equal(run.status, 1, reason);
    assert.equal(run.events.at(-1), 'first start', `${reason} still starts the old leader`);
  }
});

test('hand changes count only when exactly the chosen copies run on the hosts', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-release-tasks-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const bin = join(tmp, 'bin');
  mkdirSync(bin);
  mkdirSync(join(tmp, 'labels'));
  const script = join(tmp, 'group-L.sh');
  writeFileSync(
    script,
    readFileSync(new URL('./group-L.sh', import.meta.url), 'utf8').replaceAll(
      '"/proc/$pid/',
      `"${tmp}/proc/$pid/`,
    ),
  );
  writeFileSync(join(tmp, 'group-J.sh'), readFileSync(new URL('./group-J.sh', import.meta.url)));
  writeFileSync(join(tmp, 'nodes.tsv'), 'n1 a\nn2 b\nn3 c\nn4 d\nn5 e\nn6 f\n');
  const executable = (name, body) =>
    writeFileSync(join(bin, name), `#!/usr/bin/env bash\n${body}`, { mode: 0o700 });
  executable('sudo', 'shift; exec "$@"\n');
  executable('find', 'printf "%s\\n" "$FIXTURE/bin/ctr"\n');
  executable(
    'ctr',
    `case "$3 $5" in
  "namespaces "*) echo org ;;
  "-n tasks") echo "TASK PID STATUS"; cat "$FIXTURE/$HOST" ;;
  "-n containers") cat "$FIXTURE/labels/$7" ;;
esac
`,
  );
  executable('ssh', 'export HOST=$1; shift; [[ -e $FIXTURE/$HOST ]] || exit 255; exec "$@"\n');
  const id = '00000000-0000-4000-8000-000000000001';
  const task = (pid, replica, permit, args, labels) => {
    mkdirSync(join(tmp, 'proc', pid), { recursive: true });
    writeFileSync(join(tmp, 'proc', pid, 'cmdline'), `${args.join('\0')}\0`);
    const execution = [
      id,
      id,
      3,
      replica,
      1,
      `00000000-0000-0000-0000-${permit.toString(16).padStart(12, '0')}`,
    ].join(':');
    writeFileSync(
      join(tmp, 'labels', `copy-${pid}`),
      JSON.stringify({ Labels: labels ?? { 'canaveral.execution': execution } }),
    );
  };
  const httpd = (root) => ['httpd', '-f', '-p', '8080', '-h', root];
  const shell = ['/bin/sh', '-ec', 'mkdir -p /tmp/www; exec httpd -f -p 8080 -h /tmp/www'];
  task('11', 0, 171, httpd('/tmp/www'));
  task('12', 1, 172, httpd('/tmp/www'));
  task('13', 2, 173, httpd('/tmp/www'));
  task('14', 1, 172, shell);
  task('21', 0, 180, httpd('/www'));
  task('31', 0, 190, httpd('/www'));
  task('41', 0, 200, ['sleep', '601']);
  task('51', 1, 172, httpd('/tmp/www'), {});
  const report = (replica, permitId, state = 'ready', generation = 3) => ({
    replica,
    permitId,
    state,
    generation,
  });
  const service = (...observed) => JSON.stringify({ generation: 3, observed });
  const ready = [report(0, 171), report(1, 172)];
  const runs = (
    hosts,
    { web = service(...ready), witness = service(report(0, 190)), state = 'RUNNING' } = {},
  ) => {
    for (const [index, pids] of hosts.entries()) {
      const file = join(tmp, `n${index + 4}`);
      rmSync(file, { force: true });
      if (pids) {
        writeFileSync(file, pids.map((pid) => `copy-${pid} ${pid} ${state}\n`).join(''));
      }
    }
    return spawnSync(
      'bash',
      [
        '-uo',
        'pipefail',
        '-c',
        `source "$1"
      org=o witness_project=w
      cli() { [[ $* == 'service show web' ]] && printf '%s\n' "$FAKE_WEB"; }
      api() { [[ $* == '--output json service --organisation o --project w show witness' ]] && printf '%s\n' "$FAKE_WITNESS"; }
      release_runs_hand_changes`,
        'bash',
        script,
      ],
      {
        encoding: 'utf8',
        env: {
          ...process.env,
          FAKE_WEB: web,
          FAKE_WITNESS: witness,
          FIXTURE: tmp,
          CVL_TEST_TMP: tmp,
          CVL_SSH: join(bin, 'ssh'),
          PATH: `${bin}:${process.env.PATH}`,
        },
      },
    );
  };
  const exact = runs([['11'], ['12', '31'], []]);
  assert.equal(exact.status, 0, exact.stderr);
  const failures = {
    'a startup shell in place of a web server': [[['11'], ['14', '31'], []]],
    'an unknown task in place of the witness': [[['11'], ['12', '41'], []]],
    'the worker in place of the witness': [[['11'], ['12', '21'], []]],
    'a third web copy': [[['11'], ['12', '31'], ['13']]],
    'the stopped worker': [[['11'], ['12', '31'], ['21']]],
    'an unknown task': [[['11'], ['12', '31'], ['41']]],
    'a task without its label': [[['11'], ['51', '31'], []]],
    'a task whose container cannot be read': [[['11'], ['12', '31'], ['61']]],
    'one copy twice': [[['11'], ['12', '31'], ['12']]],
    'a missing web copy': [[['11'], ['31'], []]],
    'a missing witness': [[['11'], ['12'], []]],
    'a host that does not answer': [[['11'], ['12', '31'], null]],
    'tasks that do not run': [[['11'], ['12', '31'], []], { state: 'STOPPED' }],
    'a web copy that is not ready': [
      [['11'], ['12', '31'], []],
      { web: service(ready[0], report(1, 172, 'starting')) },
    ],
    'three ready web copies': [
      [['11'], ['12', '31'], ['13']],
      { web: service(...ready, report(2, 173)) },
    ],
    'an unreadable service': [[['11'], ['12', '31'], []], { web: '' }],
    'an unreadable witness': [[['11'], ['12', '31'], []], { witness: '' }],
  };
  for (const [reason, [hosts, options]] of Object.entries(failures)) {
    assert.equal(runs(hosts, options).status, 1, reason);
  }
});

test('a refused address move passes only while the source keeps serving', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-refused-move-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const group = readFileSync(new URL('./group-M.sh', import.meta.url), 'utf8');
  const functions = [
    /^source_still_serves\(\) \{[\s\S]+?^\}/m,
    /^  live_move_refused\(\) \{[\s\S]+?^  \}/m,
  ].map((pattern) => group.match(pattern)?.[0]);
  assert.ok(functions.every(Boolean));
  const run = (values = {}) => {
    rmSync(join(tmp, 'pages'), { force: true });
    return spawnSync(
      'bash',
      [
        '-uc',
        `
      scratch=$1 public_address=fixed initial_mac=source initial_serial=serial route=route generation=3 lost_node=n4
      sudo() { return "$FLUSH"; }
      sleep() { :; }
      capture_move() { return "$MOVE"; }
      move_report() { printf 'cli_exit=%s' "$1"; }
      error_code() { printf '%s' "$PROBLEM"; }
      recovery_page() { [[ $1 == fixed ]] && echo page >>"$scratch/pages" && (( $(wc -l <"$scratch/pages") <= PAGES )); }
      neighbour_is() { [[ $1 == "$MAC" ]]; }
      fixed_serial() { printf '%s' "$SERIAL"; }
      retry_read() { "$@"; }
      hostname_cli() { [[ $* == 'status route' ]] && printf '%s\n' "$HOSTNAME_STATUS"; }
      touch "$scratch/move.error"
      ${functions.join('\n')}
      live_move_refused
    `,
        'bash',
        tmp,
      ],
      {
        encoding: 'utf8',
        env: {
          ...process.env,
          FLUSH: '0',
          MOVE: '5',
          PAGES: '5',
          MAC: 'source',
          PROBLEM: 'hostname_address_source_unconfirmed',
          SERIAL: 'serial',
          HOSTNAME_STATUS: '{"nodes":["n4"],"generation":3}',
          ...values,
        },
      },
    );
  };
  const kept = run();
  assert.equal(kept.status, 0, kept.stderr);
  assert.equal(kept.stdout, 'cli_exit=5 source_samples=5 source_serves=1');
  for (const values of [
    { MOVE: '0' },
    { PROBLEM: 'unavailable' },
    { FLUSH: '1' },
    { PAGES: '0' },
    { PAGES: '4' },
    { MAC: 'target' },
    { SERIAL: '' },
    { HOSTNAME_STATUS: '' },
    { HOSTNAME_STATUS: '{"nodes":["n5"],"generation":3}' },
    { HOSTNAME_STATUS: '{"nodes":["n4"],"generation":4}' },
  ]) {
    assert.notEqual(run(values).status, 0, JSON.stringify(values));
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
  assert.equal(
    (summary.match(/\| not run \|/g) ?? []).length,
    unrun('all', 'inventory only').length - 1,
  );
});

test('priority runner evidence leaves installed promises unverified', async () => {
  const { completeResults, failedChecks, summarize } = await import('./summary.mjs');
  const gaps = unrun('K', 'nested KVM unavailable in the installed host');
  const runner = {
    lane: 'K',
    preflight: 'runner microVM fallback',
    status: 'pass',
    measurement: 'filesKept=true sameLease=true',
  };
  const records = [runner, ...gaps];
  assert.deepEqual(completeResults(records, ['K']), records);
  assert.deepEqual(failedChecks(records, ['K']), []);
  assert.deepEqual(failedChecks(gaps, ['K']), gaps);
  assert.equal(failedChecks([runner], ['K']).length, 8);
  assert.equal(failedChecks([...records, { ...gaps[0], status: 'fail' }], ['K']).length, 1);
  const summary = summarize(records, ['K']);
  assert.match(summary, /Group K ran 0 of 8 installed checks/);
  assert.match(
    summary,
    /Nested KVM was unavailable in the installed host\. The runner fallback passed on the GitHub runner\./,
  );
  assert.match(summary, /runner microVM fallback \| pass \| filesKept=true sameLease=true/);
  assert.equal((summary.match(/\| K \|.*\| not run \| nested KVM unavailable/g) ?? []).length, 8);
});

test('priority setup replays safe operations and a measured command limit fails without a retry', async (t) => {
  const scratch = mkdtempSync(join(tmpdir(), 'cvl-priority-test-'));
  t.after(() => rmSync(scratch, { recursive: true, force: true }));
  const host = 'fixture-host';
  const key = join(scratch, 'key');
  const cli = join(scratch, 'canaveral');
  const preload = join(scratch, 'mock-fetch.mjs');
  const offers = join(scratch, 'offers');
  const results = join(scratch, 'results.jsonl');
  const requests = join(scratch, 'requests.jsonl');
  const acknowledgements = join(scratch, 'acknowledgements.jsonl');
  const secret = 'cnv_key_fixture_keep_private';
  writeFileSync(key, secret);
  const ssh = join(scratch, 'fixture-ssh');
  writeFileSync(
    ssh,
    `#!/bin/bash
[[ $# == 8 && $2 == sudo && $3 == -n && $4 == tail && $5 == -c && $6 == 65536 && $7 == -- ]] || exit 2
cat <<'SERIAL'
secret: cnv_key_fixture_keep_private
canaveral-agent process limit concurrent_commands mutation=2 count=4 limit=4
canaveral-agent process limit spawn_would_block mutation=1 count=0 limit=4
canaveral-agent process limit concurrent_commands mutation=1 count=4 limit=4 private-address
SERIAL
  `,
    { mode: 0o700 },
  );
  writeFileSync(
    preload,
    `
import assert from 'node:assert/strict';
import {appendFileSync} from 'node:fs';
let requests = 0;
globalThis.fetch = async (url, options) => {
  assert.equal(new URL(url).pathname, '/api/v1/organisations/org/projects/project/ephemeral-choices');
  assert.equal(options.headers.Authorization, 'ProjectKey ' + ${JSON.stringify(secret)});
  appendFileSync(${JSON.stringify(offers)}, 'offer\\n');
  if (++requests === 1) return Response.json({code: 'unavailable', detail: ${JSON.stringify(secret)}}, {status: 503});
  return Response.json({items: [{image: 'priority-trial', kind: 'linux_sandbox', architecture: 'x86_64'}]});
};
`,
  );
  writeFileSync(
    cli,
    `#!/usr/bin/env node
const fs = require('node:fs');
const readline = require('node:readline');
const path = process.env.CVL_TEST_REQUESTS;
const host = ${JSON.stringify(host)};
let submissions = 0;
if (process.argv.includes('mcp')) {
  readline.createInterface({input: process.stdin}).on('line', line => {
    const {id, params: {name, arguments: args}} = JSON.parse(line);
    let answer;
    if (name === 'environment_request') {
      fs.appendFileSync(path, JSON.stringify(args) + '\\n');
      ++submissions;
      answer = submissions === 1 || submissions === 4 ?
        {status: 503, code: 'outcome_unknown', apiCode: 'unavailable', detail: ${JSON.stringify(secret)}} :
        {value: {state: 'waiting'}};
    } else if (name === 'capabilities_list') {
      answer = {value: {channel: 'fixture-channel'}};
    } else if (name === 'commands_run') {
      if (process.env.CVL_TEST_LIMIT) {
        fs.appendFileSync(path, JSON.stringify({command: args.mutation}) + '\\n');
        answer = {status: 422, code: 'limit_exceeded'};
      } else {
        answer = {value: {command: 1, result: {code: 0,
          stdout: {offset: 12, size: 36, eof: true, data: '12345678-1234-1234-1234-123456789abc'},
          stderr: {offset: 4, size: 3, eof: true, data: 'err'},
        }}};
      }
    } else if (name === 'commands_inspect') {
      fs.appendFileSync(process.env.CVL_TEST_ACKS, JSON.stringify(args) + '\\n');
      answer = {value: {}};
    }
    console.log(JSON.stringify({id, result: {structuredContent: answer}}));
  });
} else if (process.argv.includes('work')) {
  const running = fs.readFileSync(path, 'utf8').trim().split('\\n').map(line => ({
    work: {id: JSON.parse(line).requestId}, nodeId: host,
  }));
  console.log(JSON.stringify({running}));
} else {
  const id = process.argv.at(-1);
  console.log(JSON.stringify({id, state: 'ready', lease: {id}}));
}
`,
    { mode: 0o700 },
  );
  const outcome = await promisify(execFile)(
    process.execPath,
    [
      '--import',
      preload,
      fileURLToPath(new URL('./group-K.mjs', import.meta.url)),
      'org',
      'project',
      host,
      'private-address',
      scratch,
      key,
    ],
    {
      timeout: 10_000,
      env: {
        ...process.env,
        CVL_CLI: cli,
        CVL_PORT: '12345',
        CVL_SESSION: key,
        CVL_RESULTS: results,
        CVL_TEST_REQUESTS: requests,
        CVL_TEST_ACKS: acknowledgements,
      },
    },
  ).then(
    () => assert.fail('trial did not propagate the measured refusal'),
    (error) => error,
  );
  assert.equal(outcome.code, 1);
  const submitted = readFileSync(requests, 'utf8').trim().split('\n').map(JSON.parse);
  assert.equal(readFileSync(offers, 'utf8'), 'offer\noffer\n');
  assert.equal(submitted.length, 4);
  const acks = readFileSync(acknowledgements, 'utf8').trim().split('\n').map(JSON.parse);
  assert.deepEqual(
    acks,
    submitted.slice(1, 3).map(({ requestId }) => ({
      requestId,
      leaseId: requestId,
      channel: 'fixture-channel',
      command: 1,
      stdout: 48,
      stderr: 7,
    })),
  );
  assert.equal(submitted[0].operationId, submitted[1].operationId);
  assert.equal(submitted[0].requestId, submitted[1].requestId);
  const recorded = readFileSync(results, 'utf8');
  const rows = recorded.trim().split('\n').map(JSON.parse);
  assert.deepEqual(
    rows.map((row) => row.status),
    ['pass', 'pass', 'fail'],
  );
  const evidence = JSON.parse(rows[2].measurement);
  assert.equal(evidence.step, 'equal sandboxes keep running');
  assert.equal(evidence.waitingFor, 'equal sandboxes keep running');
  assert.deepEqual(evidence.lastApi, {
    operation: 'environment_request',
    status: 503,
    code: 'unavailable',
    state: null,
  });
  assert.equal(evidence.retryCount, 0);
  assert.ok(Number.isInteger(evidence.elapsedMs));
  assert.doesNotMatch(
    recorded + outcome.stdout + outcome.stderr,
    /cnv_key_fixture_keep_private|private-address|127\.0\.0\.1/,
  );

  writeFileSync(requests, '');
  writeFileSync(results, '');
  const commandFailure = await promisify(execFile)(
    process.execPath,
    [
      '--import',
      preload,
      fileURLToPath(new URL('./group-K.mjs', import.meta.url)),
      'org',
      'project',
      host,
      'private-address',
      scratch,
      key,
    ],
    {
      timeout: 10_000,
      env: {
        ...process.env,
        CVL_CLI: cli,
        CVL_SSH: ssh,
        CVL_PORT: '12345',
        CVL_SESSION: key,
        CVL_RESULTS: results,
        CVL_TEST_REQUESTS: requests,
        CVL_TEST_LIMIT: '1',
      },
    },
  ).then(
    () => assert.fail('trial did not propagate the command refusal'),
    (error) => error,
  );
  assert.equal(commandFailure.code, 1);
  const commandRows = readFileSync(results, 'utf8');
  const failure = JSON.parse(JSON.parse(commandRows.trim().split('\n').at(-1)).measurement);
  assert.equal(failure.step, 'seed first sandbox');
  assert.equal(failure.lastApi.code, 'limit_exceeded');
  assert.equal(failure.retryCount, 0);
  assert.deepEqual(failure.commandLimit, {
    mutation: 1,
    serial: 'matched',
    reason: 'spawn_would_block',
    count: 0,
    limit: 4,
    counter: 'tracked_commands',
  });
  assert.equal(
    readFileSync(requests, 'utf8')
      .trim()
      .split('\n')
      .map(JSON.parse)
      .filter((record) => record.command === 1).length,
    1,
  );
  assert.doesNotMatch(
    commandRows + commandFailure.stdout + commandFailure.stderr,
    /cnv_key_fixture_keep_private|private-address|127\.0\.0\.1/,
  );
});

test('CLI refusal diagnostics show the exit and problem, with bounded redacted text', () => {
  const code = 'hostname_address_source_unconfirmed';
  assert.equal(
    cliRefusal(JSON.stringify({ code, title: 'Source is still active' }), 5),
    'cli_exit=5 problem=hostname_address_source_unconfirmed message="Source is still active"',
  );
  assert.equal(cliRefusal('', 0), 'cli_exit=0 problem=none message=""');
  assert.equal(
    cliRefusal('error: unknown argument\nusage: command', 2),
    'cli_exit=2 problem=none message="error: unknown argument"',
  );
  const report = cliRefusal(
    `warning\n${JSON.stringify({
      code: 'outcome_unknown',
      apiCode: code,
      title: 'source '.repeat(60),
    })}`,
    8,
  );
  assert.ok(report.startsWith('cli_exit=8 problem=hostname_address_source_unconfirmed message='));
  assert.equal(JSON.parse(report.split(' message=')[1]).length, 200);
  assert.ok(
    !cliRefusal(JSON.stringify({ code, title: 'password=public-test-value' }), 5).includes(
      'public-test-value',
    ),
  );
});

test('address move measures the first fixed-address answer and rejects early service', () => {
  const address = '192.0.2.27';
  const response = (at, ms, ok) => ({
    visitor: address,
    at,
    ms,
    ok,
    answeredBy: ok ? address : null,
  });
  const visits = [
    response(10, 5, true),
    response(25, 30, false),
    response(40, 4, false),
    response(60, 4, true),
    response(62, 1, true),
  ];
  assert.deepEqual(addressMoveEvidence(visits, address, 20, 45, 50, 90, true), {
    passed: true,
    sourceGrantWait: true,
    failedRequests: 2,
    powerCutToFirstAnswerMs: 43,
    confirmationToFirstAnswerMs: 18,
  });
  assert.equal(addressMoveEvidence(visits, address, 20, 45, 50, 90, false).passed, false);
  assert.equal(
    addressMoveEvidence([...visits, response(30, 2, true)], address, 20, 45, 50, 90, true).passed,
    false,
  );
  assert.equal(
    addressMoveEvidence(
      visits.filter((visit) => visit.at < 50),
      address,
      20,
      45,
      50,
      90,
      true,
    ).passed,
    false,
  );
});

test('key retirement fails if any managed key file still holds the old key', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-key-retirement-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const key = join(tmp, 'service-secrets-wrapping-key');
  const script = fileURLToPath(new URL('./secrets-key-files.sh', import.meta.url));
  const run = (mode, input) => spawnSync('bash', [script, mode, key], { encoding: 'utf8', input });
  const previous = 'synthetic-previous-key';
  writeFileSync(`${key}.offered`, previous);
  const current = run('current');
  assert.equal(current.status, 0, current.stderr);
  assert.match(current.stdout, /^[0-9a-f]{64}\n$/);

  writeFileSync(key, 'synthetic-successor-key');
  assert.equal(run('retired', current.stdout).status, 1);
  rmSync(`${key}.offered`);
  for (const left of [
    `${key}.key-synthetic-id`,
    `${key}.candidate-synthetic-id`,
    join(tmp, '.tmpSynthetic'),
  ]) {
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
  assert.deepEqual(results[0], { lane: 'H', preflight: 'result artifact missing', status: 'fail' });
  assert.equal(results.length, 10);
  assert.ok(results.slice(1).every((row) => row.group === 'H' && row.status === 'not run'));
});

test('guest diagnostics redact secrets and prefix guest output', async () => {
  const { safeTail } = await import('./diagnostics.mjs');
  const log = safeTail(
    [
      'old',
      'cloud-init step failed',
      'secret token missing',
      'control_leader_address_unavailable',
      '::warning::guest message',
      '-----BEGIN OPENSSH PRIVATE KEY-----',
      'private material',
      '-----END OPENSSH PRIVATE KEY-----',
      `credential: ${'a'.repeat(65)}`,
    ].join('\n'),
    5,
  );
  assert.match(log, /\| ::warning::guest message/);
  assert.match(log, /secret token missing/);
  assert.match(log, /control_leader_address_unavailable/);
  assert.match(log, /\[sensitive line omitted\]/);
  assert.doesNotMatch(log, /private material|BEGIN|a{32}/);
  assert.ok(log.split('\n').every((line) => line.startsWith('| ')));
});

test('guest diagnostics include group J failures', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-group-j-diagnostics-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const log = join(tmp, 'group-J.log');
  const unrelated = join(tmp, 'group-Z.log');
  writeFileSync(log, 'no confirmed leader during the outage\n');
  writeFileSync(unrelated, 'unrelated guest output\n');
  const diagnostics = fileURLToPath(new URL('./diagnostics.mjs', import.meta.url));
  const result = spawnSync(process.execPath, [diagnostics, log, unrelated], { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /group-J\.log\n\| no confirmed leader during the outage\n/);
  assert.doesNotMatch(result.stdout, /group-Z|unrelated guest output/);
});

test('HTTPS settling uses three fresh and agreeing daemon reports', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-https-status-test-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const ssh = join(tmp, 'ssh');
  writeFileSync(
    ssh,
    `#!/usr/bin/env bash
set -euo pipefail
address=$1
shift
[[ $1 == sudo && $2 == -n && $3 == bash && $4 == -euc ]]
[[ $5 == *'cat /run/canaveral-core/status.json'* ]]
cat "$CVL_REPORT_FIXTURE/$address"
`,
    { mode: 0o700 },
  );
  const leader = '00000000-0000-0000-0000-000000000003';
  // Report and RaftLeader wire names from local_status.rs, with fixed times.
  const knownLeader = { status: 'known', nodeId: leader, term: 4 };
  const sample = (address, status = knownLeader, reportedAt = 104) => {
    const report = {
      stateDirectory: '/var/lib/canaveral-core/store',
      reportedAt,
      schemaVersion: null,
      lastApplied: 11,
      snapshotBuildFailures: null,
      snapshotLastIndex: null,
      raftRunning: true,
      raftLeader: status,
      member: false,
    };
    writeFileSync(join(tmp, address), `105 102\n${JSON.stringify(report)}`);
  };
  const settle = (script, nodes = 'one two three host') =>
    spawnSync(
      'bash',
      ['-euc', `set -o pipefail; source "$CVL_CONTROL_HELPERS"; sleep() { :; }; ${script}`],
      {
        encoding: 'utf8',
        env: {
          ...process.env,
          CVL_SSH: ssh,
          CVL_NODES: nodes,
          CVL_REPORT_FIXTURE: tmp,
          CVL_CONTROL_HELPERS: fileURLToPath(new URL('./control.sh', import.meta.url)),
        },
      },
    );
  for (const address of ['one', 'two', 'three']) {
    sample(address);
  }
  const known = settle('settled_control_term');
  assert.equal(known.status, 0, known.stderr);
  assert.deepEqual(JSON.parse(known.stdout), [leader, 4]);
  assert.equal(settle('settled_control').status, 0);
  assert.equal(settle('settled_control', 'one two').status, 1);

  sample('two', { status: 'known', nodeId: leader, term: 6 });
  assert.equal(settle('settled_control').status, 1);
  sample('two', { status: 'unknown', reason: 'quorum_unavailable' });
  assert.equal(settle('settled_control').status, 1);
  sample('two', { status: 'known', nodeId: leader, term: 4 }, 102);
  assert.equal(settle('settled_control').status, 1);

  const diagnostics = settle('wait_for() { return 1; }; wait_for_control 1');
  assert.equal(diagnostics.status, 1);
  assert.equal((diagnostics.stderr.match(/^control /gm) ?? []).length, 3);
  assert.match(diagnostics.stderr, /control two leader: .*"status":"stale"/);
  assert.doesNotMatch(diagnostics.stderr, /stateDirectory/);
});

test('management reads retry temporary errors and leave permanent errors visible', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-management-retry-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const control = fileURLToPath(new URL('./control.sh', import.meta.url));
  const result = spawnSync(
    'bash',
    [
      '-euc',
      `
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
  `,
    ],
    { encoding: 'utf8', env: { ...process.env, scratch: tmp, CVL_CONTROL_HELPERS: control } },
  );
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { ok: true });
  assert.match(result.stderr, /"code":"forbidden"/);
  assert.equal(readFileSync(join(tmp, 'fatal-attempts'), 'utf8'), 'attempt\n');
});

test('continuous requests fail on a long gap, many failures or no answer at the end', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-requests-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const file = join(tmp, 'requests');
  const control = fileURLToPath(new URL('./control.sh', import.meta.url));
  // Four requests in a second, from 0 to 60 seconds.
  const judge = (answered) => {
    const lines = Array.from(
      { length: 240 },
      (_, index) => `${index * 250} ${answered(index * 250) ? 1 : 0}`,
    );
    writeFileSync(file, `${lines.join('\n')}\n`);
    return spawnSync(
      'bash',
      ['-euc', 'source "$1"; continuous_requests "$2" 0 60000', 'bash', control, file],
      { encoding: 'utf8' },
    );
  };
  const short = judge((at) => at < 20_000 || at >= 23_000);
  assert.equal(short.status, 0, short.stderr);
  assert.equal(short.stdout, 'requests=240 failed=12 longest_gap_ms=3250');
  for (const answered of [
    () => false,
    (at) => at < 45_000,
    (at) => at >= 11_000,
    (at) => at < 20_000 || at >= 31_000,
    (at) => at % 1000 !== 0,
  ]) {
    const result = judge(answered);
    assert.equal(result.status, 1, result.stdout);
    assert.match(result.stdout, /^requests=240 failed=\d+ longest_gap_ms=\d+$/);
  }
  writeFileSync(file, '');
  assert.equal(
    spawnSync('bash', [
      '-euc',
      'source "$1"; continuous_requests "$2" 0 60000',
      'bash',
      control,
      file,
    ]).status,
    1,
  );
});

test('a renewal passes only after the new certificate has answered for a while', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const group = fileURLToPath(new URL('./group-F.sh', import.meta.url));
  const renew = (broken) =>
    spawnSync(
      'bash',
      [
        '-uc',
        `
    source "$1"
    scratch=$2 broken=$3
    wait_for() { :; }
    sleep() { :; }
    asked() { cat "$scratch/asked"; }
    echo 0 >"$scratch/asked"
    https_answer() { echo $(($(asked) + 1)) >"$scratch/asked"; if (($(asked) >= broken)); then return 1; fi; echo acceptance; }
    serial() { if (($(asked) >= 5)); then echo serial=2; else echo serial=1; fi; }
    renewal
  `,
        'bash',
        group,
        tmp,
        String(broken),
      ],
      { encoding: 'utf8' },
    );
  const good = renew(1000);
  assert.equal(good.status, 0, good.stderr);
  assert.equal(good.stdout, 'requests=24 failures=0 certificates=2 after_renewal=20');
  assert.equal(renew(6).status, 1);
});

test('the summary names the groups that were not selected', async () => {
  const { summarize } = await import('./summary.mjs');
  assert.match(summarize([], ['B']), /nothing is known of: A, C, D, E, F, G, H, I, J, K, L, M\./);
  const all = [...new Set(unrun('all').map((record) => record.group))];
  assert.doesNotMatch(summarize([], all), /nothing is known/);
});

test('the first reservation of a service comes from any control node, after the loss', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-reserved-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const ssh = join(tmp, 'ssh');
  writeFileSync(ssh, '#!/usr/bin/env bash\ncat "$CVL_JOURNALS/$1"\n', { mode: 0o700 });
  const line = (service, timestamp, condition = 'control_replacement_reserved') =>
    `${JSON.stringify({ timestamp, level: 'INFO', fields: { condition, service, replica: 1 } })}\n`;
  writeFileSync(
    join(tmp, 'one'),
    `plain text\n"a string"\n${line(
      'high',
      '2026-12-30T01:00:00.900000Z',
    )}${line('high', '2026-12-30T01:00:05.250999Z', 'control_replacement_offered')}`,
  );
  writeFileSync(
    join(tmp, 'two'),
    line('low', '2026-12-30T01:00:09.100000Z') + line('high', '2026-12-30T01:00:08.500000Z'),
  );
  writeFileSync(join(tmp, 'three'), line('high', '2026-12-30T01:00:09.000000Z'));
  const since = Date.parse('2026-12-30T01:00:01Z');
  const first = (service, nodes = 'one two three') =>
    spawnSync(
      'bash',
      [
        '-uc',
        'set -o pipefail; source "$1"; first_reserved "$2" "$3"',
        'bash',
        fileURLToPath(new URL('./control.sh', import.meta.url)),
        service,
        String(since),
      ],
      {
        encoding: 'utf8',
        env: { ...process.env, CVL_SSH: ssh, CVL_JOURNALS: tmp, CVL_NODES: nodes },
      },
    );
  assert.equal(first('high').stdout, `${since + 7500}\n`, first('high').stderr);
  assert.equal(first('low').stdout, `${since + 8100}\n`);
  assert.equal(first('other').status, 1);
  assert.equal(first('high', 'one two').status, 1);
});

test('Group L accepts the CLI not-found response to the second default rollback', (t) => {
  const scratch = mkdtempSync(join(tmpdir(), 'cvl-stack-rollback-test-'));
  t.after(() => rmSync(scratch, { recursive: true, force: true }));
  const group = readFileSync(new URL('./group-L.sh', import.meta.url), 'utf8');
  const check = group.match(/^release_does_not_restore_rejected_version\(\) \{[\s\S]+?^\}/m)?.[0];
  assert.ok(check);
  const runner = String.raw`
    set -euo pipefail
    scratch=$1
    digest_v1=v1-digest
    connect() { [[ $1 == web ]]; }
    wait_for() { [[ $1 == 25 && $2 == release_answer && $3 == v1 ]]; }
    release_live_digests() { [[ $1 == v1-digest ]]; }
    release_cli() {
      case "$*" in
        'releases releases') printf '[{"number":4},{"number":3},{"number":2},{"number":1}]\n' ;;
        'rollback releases --yes')
          printf '%s\n' "$ROLLBACK_PROBLEM" >&2
          return "$ROLLBACK_EXIT"
          ;;
        *) return 99 ;;
      esac
    }
  `;
  const detail =
    'This app has no earlier working release to go back to. Run `stack releases releases` to list releases. Use `stack rollback releases --to NUMBER` to install a specific release.';
  const problem = JSON.stringify({
    cause: {
      type: 'urn:canaveral:problem:not_found',
      title: 'Not found',
      status: 404,
      code: 'not_found',
      detail,
    },
    code: 'stack_stopped',
    deleteById: null,
    mayBeStopped: false,
    nextRunNeeds: null,
    resource: 'service releases',
    title: `${detail} (not_found)`,
  });
  const run = (exit) =>
    spawnSync(
      'bash',
      ['-c', `${runner}\n${check}\nrelease_does_not_restore_rejected_version`, 'bash', scratch],
      {
        encoding: 'utf8',
        env: { ...process.env, ROLLBACK_EXIT: String(exit), ROLLBACK_PROBLEM: problem },
      },
    );
  const expected = run(4);
  assert.equal(expected.status, 0, expected.stderr);
  assert.match(
    expected.stdout,
    /second_rollback_exit=4 refusal=not_found history_unchanged=1 v1_still_serving=1/,
  );
  assert.equal(run(5).status, 1);
});

test('HTTPS host loss requires four visits per second to each survivor and automatic fallback', async () => {
  const { lossEvidence, returnEvidence } = await import('./https-recovery.mjs');
  const addresses = ['192.0.2.14', '192.0.2.15', '192.0.2.16'];
  const [lost, first, second] = addresses;
  const from = 1000;
  const to = from + 130_000;
  const response = (visitor, at, answeredBy) => ({
    visitor,
    at,
    ms: 20,
    answeredBy,
    ok: answeredBy !== null,
    errors: ['no HTTPS page'],
  });
  const healthy = [];
  for (let at = from; at < to; at += 250) {
    healthy.push(
      response('any', at, first),
      response(first, at, first),
      response(second, at, second),
      response(lost, at, null),
    );
  }
  const result = lossEvidence(healthy, addresses, lost, from, from, to);
  assert.equal(result.passed, true);
  assert.equal(result.alternateMs, 20);
  assert.equal(result.visitors[first].requests, 520);
  assert.equal(result.visitors[second].longestGapMs, 250);
  assert.equal(result.visitors[lost].failed, 520);
  const sparse = healthy.filter((row) => row.visitor !== second || row.at % 500 === 0);
  assert.equal(lossEvidence(sparse, addresses, lost, from, from, to).passed, false);
  assert.equal(
    lossEvidence(
      healthy.filter((row) => row.visitor !== 'any'),
      addresses,
      lost,
      from,
      from,
      to,
    ).passed,
    false,
  );
  assert.equal(
    lossEvidence([...healthy, response(lost, from, lost)], addresses, lost, from, from, to).passed,
    false,
  );
  assert.equal(
    lossEvidence([...healthy, response('any', from, lost)], addresses, lost, from, from, to).passed,
    false,
  );
  assert.equal(lossEvidence(healthy, addresses, lost, from, from, to - 1).passed, false);
  // The power cut takes time. An answer of the lost host before its end counts for nobody.
  const cut = from + 1000;
  const cutting = [response(lost, from + 200, lost), response('any', from + 200, lost)];
  for (let at = from; at < to + 1000; at += 250) {
    cutting.push(
      response('any', at, first),
      response(first, at, first),
      response(second, at, second),
    );
    if (at >= cut) {
      cutting.push(response(lost, at, null));
    }
  }
  assert.equal(lossEvidence(cutting, addresses, lost, from, cut, to + 1000).passed, true);
  // An app that still fails now and then at the end has not settled.
  const flaky = healthy.map((row) =>
    row.visitor === first && row.at === to - 1000 ? response(first, row.at, null) : row,
  );
  assert.equal(lossEvidence(flaky, addresses, lost, from, from, to).passed, false);
  assert.equal(returnEvidence(healthy, addresses, lost, from, to).passed, true);
  const broken = healthy.map((row) =>
    row.visitor === second && row.at % 1000 === 0 ? response(second, row.at, null) : row,
  );
  assert.equal(returnEvidence(broken, addresses, lost, from, to).passed, false);
});

test('device probe sends the same proof to each voter and distinguishes a refusal from an upgrade', async (t) => {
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
      socket.end(
        'HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n',
      );
    } else {
      const problem = JSON.stringify({ code: 'client_device_revoked' });
      socket.end(
        `HTTP/1.1 401 Unauthorized\r\nContent-Length: ${Buffer.byteLength(
          problem,
        )}\r\nConnection: close\r\n\r\n${problem}`,
      );
    }
  });
  server.listen(0, '127.0.0.1');
  t.after(() => server.close());
  await once(server, 'listening');
  const { port } = server.address();
  const proof = 'fixture-id fixture-proof';
  const voters = ['/voter/1', '/voter/2', '/voter/3'];
  const probe = (path) => probeDevice(port, authority, path, 'Bearer fixture-session', proof);
  assert.deepEqual(
    await Promise.all(voters.map(probe)),
    Array.from({ length: 3 }, () => ({ status: 101 })),
  );
  removed = true;
  assert.deepEqual(
    await Promise.all(voters.map(probe)),
    Array.from({ length: 3 }, () => ({ status: 401, code: 'client_device_revoked' })),
  );
  assert.deepEqual(
    calls.map((call) => call.path).toSorted(),
    [...voters, ...voters].toSorted().map((path) => `/api/v1${path}`),
  );
  assert.ok(
    calls.every(
      (call) =>
        call.proof === proof &&
        call.authority === authority &&
        call.protocol === 'canaveral.connect.device.v1',
    ),
  );
});

test('ordinary project history requires a refusal and a nonempty personal page with only that account', async (t) => {
  const account = '00000000-0000-0000-0000-000000000001';
  const other = '00000000-0000-0000-0000-000000000002';
  const row = (id) => ({ principal: { kind: 'account', id } });
  let projectStatus = 404;
  let pages = [[], [row(account), row(account)]];
  const server = createServer((request, response) => {
    response.setHeader('content-type', 'application/json');
    if (request.url.endsWith('/mine')) {
      response.end(JSON.stringify({ items: pages.shift() }));
    } else {
      response.statusCode = projectStatus;
      response.end(JSON.stringify({ code: projectStatus === 404 ? 'not_found' : null }));
    }
  });
  server.listen(0, '127.0.0.1');
  t.after(() => server.close());
  await once(server, 'listening');
  const { port } = server.address();
  const check = () =>
    projectMemberHistory(port, '/client-connections', 'Bearer fixture-session', account);
  assert.deepEqual(await check(), { projectStatus: 404, personalRows: 2 });

  pages = [[row(account), row(other)]];
  await assert.rejects(check, /only rows for the signed-in project member/);

  projectStatus = 200;
  await assert.rejects(check, /must be refused full project history/);
});

test('device listener diagnostics show the refusal with credential values removed', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-device-listener-test-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const log = join(tmp, 'device-listener.log');
  writeFileSync(log, 'client_device_revoked\ncredential: fixture-value\n');
  const tool = fileURLToPath(new URL('./diagnostics.mjs', import.meta.url));
  const result = spawnSync(process.execPath, [tool, log], { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /[|] client_device_revoked/);
  assert.doesNotMatch(result.stdout, /fixture-value/);
});

test('device listener evidence rejects a client that died for a different reason', async (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-device-revocation-log-test-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const log = join(tmp, 'device-listener.log');
  const revoked = '{"code":"client_device_revoked"}\n';
  writeFileSync(log, `${revoked}{"code":"network_error","title":"client_device_revoked"}\n`);
  await assert.rejects(
    requireDeviceListenerRevocation(log, 0),
    /did not report client_device_revoked/,
  );

  writeFileSync(log, `{"event":"waiting","problem":{"code":"unavailable"}}\n${revoked}`);
  await requireDeviceListenerRevocation(log, 0);
});

test('the installed renewal branch selects group J by itself', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-group-j-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const output = join(tmp, 'workflow-output');
  const workflow = readFileSync(
    new URL('../../../.github/workflows/acceptance.yaml', import.meta.url),
    'utf8',
  );
  const selection = workflow.match(
    /- id: selection\n[\s\S]*?        run: \|\n([\s\S]*?)\n      - if:/,
  );
  assert.ok(selection);
  const run = spawnSync('bash', ['-euc', selection[1]], {
    encoding: 'utf8',
    env: {
      ...process.env,
      BRANCH: 'acceptance/default-renewal-j',
      REQUESTED: '',
      GITHUB_OUTPUT: output,
    },
  });
  assert.equal(run.status, 0, run.stderr);
  assert.equal(readFileSync(output, 'utf8'), 'groups=["J"]\nbinaries=true\n');
});

test('installed renewal requires automatic mode without an explicit setting or pin', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-default-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  writeFileSync(join(tmp, 'nodes.tsv'), 'seed leader\nfirst voter-1\nsecond voter-2\n');
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync(
    'bash',
    [
      '-euc',
      `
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
  `,
      'bash',
      renewal,
      tmp,
    ],
    { encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stderr);
  assert.equal(
    result.stdout,
    'voters=3 renewal=enabled explicit_setting=absent pinned_roster=absent',
  );
});

test('installed renewal requires the same task and the same page marker', () => {
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync(
    'bash',
    [
      '-euc',
      `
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
  `,
      'bash',
      renewal,
    ],
    { encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stderr);
});

test('installed renewal retries unreadable tasks but fails immediately on a replacement', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-task-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync(
    'bash',
    [
      '-euc',
      `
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
  `,
      'bash',
      renewal,
      tmp,
    ],
    { encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stderr, /original task no longer running on guest/);
  assert.match(result.stderr, /could not read running tasks on guest after 3 attempts/);
});

test('installed renewal samples the app in its task network and records tunnel failures', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-visitors-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const result = spawnSync(
    'bash',
    [
      '-euc',
      `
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
  `,
      'bash',
      renewal,
      tmp,
    ],
    { encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, '2000 0 3000 28 000\n');
});

test('installed renewal projects the survivor journal without request data', (t) => {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-journal-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const timestamp = '2026-12-30T08:13:27.350Z';
  writeFileSync(
    join(tmp, 'journal'),
    `${[
      {
        timestamp,
        fields: { message: 'api request', status: 503, authorization: 'private value' },
      },
      { timestamp, fields: { message: 'api request', status: 101 } },
      {
        timestamp,
        fields: { condition: 'client_connection_closed', cause: 'unavailable', milliseconds: 2150 },
      },
      { timestamp, target: 'openraft::raft', fields: { message: 'elected leader', term: 4 } },
      { timestamp, fields: { message: 'private response body' } },
    ]
      .map((row) => JSON.stringify(row))
      .join('\n')}\n`,
  );
  const result = spawnSync(
    'bash',
    [
      '-euc',
      `
    set -o pipefail
    source "$1"
    scratch=$2 CVL_SSH=fixture_ssh
    timeout() { [[ $1 == 12 ]]; shift; "$@"; }
    fixture_ssh() {
      [[ $* == 'voter sudo -n journalctl -u canaveral-core.service --no-pager -o cat --since @2 --until @170' ]] || return 1
      cat "$scratch/journal"
    }
    renewal_trace_journal voter 2000 169000
  `,
      'bash',
      renewal,
      tmp,
    ],
    { encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(
    result.stdout
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line)),
    [
      { time: timestamp, voter: 'voter', event: 'api_request_refused', status: 503 },
      {
        time: timestamp,
        voter: 'voter',
        event: 'client_connection_closed',
        cause: 'unavailable',
        duration_ms: 2150,
      },
      { time: timestamp, voter: 'voter', event: 'raft_leadership', term: 4 },
    ],
  );
});

function runRenewalOutage(
  t,
  {
    role = 'leader',
    terms,
    failedRecovery = false,
    recoverySpikes = false,
    failedDirect = false,
    voters = ['a', 'b', 'c'],
    defaultReady = true,
  } = {},
) {
  const tmp = mkdtempSync(join(tmpdir(), 'cvl-renewal-outage-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const control = fileURLToPath(new URL('./control.sh', import.meta.url));
  const renewal = fileURLToPath(new URL('./group-J.sh', import.meta.url));
  const power = join(tmp, 'power');
  writeFileSync(
    power,
    `#!/usr/bin/env bash
printf '%s %s\\n' "$1" "$2" >>"$CVL_TEST_TMP/events"
if [[ $1 == off ]]; then
  printf '2000\\n' >"$CVL_TEST_TMP/time.$$" &&
    mv "$CVL_TEST_TMP/time.$$" "$CVL_TEST_TMP/time"
fi
`,
  );
  writeFileSync(join(tmp, 'events'), '');
  writeFileSync(join(tmp, 'time'), '1000\n');
  writeFileSync(join(tmp, 'nodes.tsv'), 'first a\nsecond b\nthird c\n');
  writeFileSync(
    join(tmp, 'terms'),
    `${(
      terms ?? [
        ['a', 5],
        ['a', 5],
      ]
    )
      .map((term) => JSON.stringify(term))
      .join('\n')}\n`,
  );
  writeFileSync(
    join(tmp, 'roster'),
    JSON.stringify({ current: { voterSets: [voters] }, pending: null }),
  );
  const samples = [];
  const direct = [];
  for (let at = 1000; at <= 169_000; at += 250) {
    const failed = at >= 152_000 && (failedRecovery || (recoverySpikes && at % 500 === 0));
    samples.push(`${at} ${failed ? '0 3000 28 000' : '1 30 0 200'}`);
    if (at % 1000 === 0) {
      direct.push(`${at} ${failedDirect && at === 3000 ? 0 : 1}`);
    }
  }
  writeFileSync(join(tmp, 'samples'), `${samples.join('\n')}\n`);
  writeFileSync(join(tmp, 'direct'), `${direct.join('\n')}\n`);
  writeFileSync(join(tmp, 'renewal-trace.log'), '');
  const result = spawnSync(
    'bash',
    [
      '-euc',
      `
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
    # The probes read the time in parallel, so they must never find it empty.
    set_time() {
      printf '%s\\n' "$1" >"$scratch/time.$BASHPID" &&
        mv "$scratch/time.$BASHPID" "$scratch/time"
    }
    sleep() { set_time 152000; }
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
      set_time 169000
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
  `,
      'bash',
      control,
      renewal,
      tmp,
      power,
      role,
      defaultReady ? 'yes' : 'no',
    ],
    { encoding: 'utf8', timeout: 5000 },
  );
  return {
    ...result,
    events: readFileSync(join(tmp, 'events'), 'utf8').trim().split('\n'),
    trace: readFileSync(join(tmp, 'renewal-trace.log'), 'utf8'),
  };
}

test('installed renewal rechecks the cut target when leadership changes', (t) => {
  const terms = [
    ['a', 5],
    ['b', 6],
    ['b', 6],
    ['b', 6],
  ];
  const follower = runRenewalOutage(t, { role: 'follower', terms });
  assert.equal(follower.status, 0, follower.stderr);
  assert.deepEqual(follower.events, [
    'choose after settling',
    'tunnel first',
    'choose after settling',
    'tunnel second',
    'off 1',
    'write',
    'on 1',
    'settled',
    'roster',
    'default',
  ]);
  const leader = runRenewalOutage(t, { role: 'leader', terms });
  assert.equal(leader.status, 0, leader.stderr);
  assert.deepEqual(leader.events, [
    'choose after settling',
    'tunnel second',
    'choose after settling',
    'tunnel first',
    'off 2',
    'write',
    'on 2',
    'settled',
    'roster',
    'default',
  ]);
  assert.match(leader.stdout, /control_term_before=6 control_term_during=7/);
  assert.match(
    leader.trace,
    /cut_unix_ms=2000 target=second tunnel_voter=first leader_before=b term_before=6/,
  );
  assert.match(leader.trace, /first_write_accepted_ms=0/);
  assert.match(leader.trace, /voter=first reported_ms=\d+ .*"term":7/);
  assert.match(leader.trace, /voter=third reported_ms=\d+ .*"term":7/);
  const moving = runRenewalOutage(t, {
    terms: [
      ['a', 1],
      ['a', 2],
      ['a', 2],
      ['b', 3],
      ['b', 3],
      ['a', 4],
    ],
  });
  assert.equal(moving.status, 1, moving.stderr);
  assert.deepEqual(moving.events, [
    'choose after settling',
    'tunnel second',
    'choose after settling',
    'tunnel second',
    'choose after settling',
    'tunnel first',
  ]);
  assert.match(moving.stderr, /could not confirm a stable leader to cut after three attempts/);
});

test('installed renewal measures HTTP through recovery and rechecks the voters', (t) => {
  const outage = runRenewalOutage(t, { failedRecovery: true });
  assert.equal(outage.status, 1, outage.stderr);
  assert.deepEqual(outage.events.slice(-3), ['settled', 'roster', 'default']);
  assert.match(outage.stderr, /HTTP continuity failed during the power cut or recovery/);
  assert.match(outage.stdout, /powered_off_ms=150000 observed_ms=168000/);
  assert.match(
    outage.trace,
    /tunnel_voter=second sample_start_ms=150000 duration_ms=3000 curl_exit=28 http=000/,
  );
  const recovery = runRenewalOutage(t, { recoverySpikes: true });
  assert.equal(recovery.status, 1, recovery.stderr);
  assert.match(recovery.stderr, /tunnel HTTP failed its recovery limit/);
  assert.doesNotMatch(
    recovery.stderr,
    /HTTP continuity failed during the power cut or recovery|tunnel HTTP failed its outage limit/,
  );
  const direct = runRenewalOutage(t, { failedDirect: true });
  assert.equal(direct.status, 1, direct.stderr);
  assert.match(direct.stderr, /direct HTTP on the container host failed its continuity limit/);
  assert.match(
    direct.stdout,
    /tunnel_total requests=673 failed=0.*direct_app requests=169 failed=1/,
  );
  const missing = runRenewalOutage(t, { voters: ['a', 'b'] });
  assert.equal(missing.status, 1, missing.stderr);
  assert.match(missing.stderr, /did not report all three expected voters/);
  const noRenewal = runRenewalOutage(t, { defaultReady: false });
  assert.equal(noRenewal.status, 1, noRenewal.stderr);
  assert.match(noRenewal.stderr, /default ordinary renewal was not ready/);
});
