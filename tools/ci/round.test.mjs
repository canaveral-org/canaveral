import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';

import { parse } from 'yaml';

import { skippedTests } from './check-stack.mjs';
import {
  consoleCoverage,
  consoleDaemonTests,
  expand,
  groupChecks,
  nativeGroups,
  ownTests,
  parseTests,
  partialSuites,
  runCheck,
  splitTargets,
  summarize,
  targetFlag,
} from './round.mjs';

const cargo = (...args) => ({ command: 'cargo', args, directory: '.' });
const quiet = async (work) => {
  const write = process.stdout.write;
  process.stdout.write = () => true;
  try {
    return await work();
  } finally {
    process.stdout.write = write;
  }
};
const failing = (...names) =>
  `\nfailures:\n\n---- ${names[0]} stdout ----\npanicked\n\n\nfailures:\n${names.map((name) => `    ${name}\n`).join('')}\ntest result: FAILED. 3 passed; ${names.length} failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n`;
const passing = (count) =>
  `\ntest result: ok. ${count} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n`;

test('the round runs each planned check once and builds started programs first', () => {
  const builds = [
    cargo('build', '-p', 'canaveral-agent', '--locked'),
    cargo('build', '-p', 'canaveral-cli', '--locked'),
  ];
  const console = (...args) => ({ command: 'cargo', args, directory: 'src/apps/console' });
  const targets = ['a', 'b', 'c', 'd', 'e'].map((name) => `--test=${name}`);
  const checks = [
    { command: 'node', args: ['tools/ci/check-links.mjs'], directory: '.' },
    { command: 'node', args: ['--test', 'a.test.mjs'], directory: '.' },
    cargo('fmt', '--all', '--check'),
    ...builds,
    cargo('clippy', '-p', 'canaverald'),
    cargo('clippy', '-p', 'canaveral-volume'),
    cargo('test', '-p', 'canaverald', '--locked', '--', '--skip', 'smoke'),
    cargo('test', '-p', 'canaveral-domain-access'),
    cargo('test', '-p', 'canaveral-unheard-of'),
    console('clippy', '--all-targets'),
    console('test', '--locked', '--lib', '--bins', ...targets),
  ];
  const groups = groupChecks(checks);
  assert.equal(new Set(groups.map((group) => group.id)).size, groups.length);
  const placed = groups.flatMap((group) => group.checks);
  for (const check of checks.filter(
    (check) => !builds.includes(check) && !(check.directory !== '.' && check.args[0] === 'test'),
  )) {
    const own = placed.filter(
      ({ args, directory }) => directory === check.directory && args.join() === check.args.join(),
    );
    const shards = own.map(({ shard }) => shard).filter(Boolean);
    assert.equal(own.length, shards.length || 1, check.args.join(' '));
    assert.deepEqual(
      shards.map(([shard]) => shard),
      shards.map((_, index) => index + 1),
    );
    assert.ok(shards.every(([, count]) => count === shards.length));
  }
  const consoleTests = placed
    .filter((check) => check.directory !== '.' && check.args[0] === 'test')
    .flatMap((check) => check.args.slice(2));
  assert.deepEqual(consoleTests.toSorted(), ['--bins', '--lib', ...targets].toSorted());
  for (const group of groups) {
    const starts = group.checks.some(
      ({ args }) => args[0] === 'test' && /canaverald|domain-access/.test(args.join()),
    );
    assert.deepEqual(group.prepare, starts ? builds : [], group.id);
  }
  // The round saves no cache, so each one it asks for is saved by a job of core.
  const { jobs } = parse(
    readFileSync(new URL('../../.github/workflows/core.yaml', import.meta.url), 'utf8'),
  );
  const saved = new Set(
    Object.values(jobs)
      .filter((job) =>
        JSON.stringify([job['runs-on'], job.strategy?.matrix]).includes('"ubuntu-24.04"'),
      )
      .flatMap((job) => job.steps.map((step) => step.with?.build)),
  );
  const native = nativeGroups(['core/vm-linux'], { 'core/vm-linux': { steps: [] } }, []);
  assert.equal(native.length, 2);
  const daemon = consoleCoverage(
    ['core/console'],
    parse(readFileSync(new URL('local-suites.yaml', import.meta.url), 'utf8')),
  );
  for (const { id, cache } of [...groups, ...native, ...daemon]) {
    assert.ok(!cache || saved.has(cache), `${id}: ${cache}`);
  }
});

test('a change of the Console compares the map with its compiled tests', () => {
  const suites = parse(readFileSync(new URL('local-suites.yaml', import.meta.url), 'utf8'));
  assert.deepEqual(consoleCoverage(['core/sdk'], suites), []);
  const [
    {
      prepare: [, , build],
      checks: [check],
    },
  ] = consoleCoverage(['core/console'], suites);
  assert.deepEqual(
    [build.args.at(-1), build.directory],
    ['cargo test --locked --features daemon-integration --no-run', 'src/apps/console'],
  );
  assert.deepEqual(
    [check.args.at(-1), check.directory],
    ['node tools/ci/check-coverage.mjs --job core/console', '.'],
  );
});

test('a change of the Console runs its tests against a real daemon', async () => {
  const suites = parse(readFileSync(new URL('local-suites.yaml', import.meta.url), 'utf8'));
  const [
    {
      cache,
      prepare: [toolchain, daemon],
      checks: [, ...checks],
    },
  ] = consoleCoverage(['core/console'], suites);
  assert.deepEqual(
    [toolchain, daemon].map(({ args, directory }) => [args.at(-1), directory]),
    [
      ['tools/ci/retry.sh rustup toolchain install', '.'],
      ['cargo build --locked -p canaverald -p canaveral-cli --bin canaverald --bin canaveral', '.'],
    ],
  );
  assert.equal(cache, 'daemon-binary');
  const programs = consoleDaemonTests();
  assert.ok(programs.length);
  assert.deepEqual(
    checks,
    programs.map(({ target, filters }) => ({
      command: 'cargo',
      args: [
        'test',
        '--locked',
        '--features',
        'daemon-integration',
        `--test=${target}`,
        '--',
        ...filters,
      ],
      directory: 'src/apps/console',
      env: { CANAVERAL_CONSOLE_TEST_DAEMON: '$REPO_ROOT/target/debug/canaverald' },
    })),
  );
  const [check] = checks;
  // A program whose filter matches nothing is a failure, not a pass without tests.
  assert.equal(
    (
      await quiet(() =>
        runCheck(
          check,
          async () => ({ ok: true, output: '' }),
          () => [],
        ),
      )
    ).status,
    'failed',
  );

  // The compiler, the tests and their repeats all get the settings of the suite.
  const settings = [];
  const answers = [
    { ok: true, output: '' },
    { ok: false, output: failing('installed::a') },
    { ok: true, output: passing(1) },
  ];
  const result = await quiet(() =>
    runCheck(
      check,
      async (command, args, directory, silent, env) => {
        settings.push(env);
        return answers[Math.min(settings.length, 3) - 1];
      },
      () => [{ args: ['test', '--test', 'start'], names: ['installed::a', 'b', 'c', 'd'] }],
    ),
  );
  assert.equal(result.status, 'repeated');
  assert.equal(settings.length, 7);
  assert.ok(settings.every((env) => env === check.env));
  assert.deepEqual(expand(check.env), {
    CANAVERAL_CONSOLE_TEST_DAEMON: `${process.cwd()}/target/debug/canaverald`,
  });
});

test('no Console test that starts a daemon is left out without an error', () => {
  const root = mkdtempSync(join(tmpdir(), 'round-'));
  const directory = join(root, 'tests');
  const url = pathToFileURL(`${directory}/`);
  const gate = '#[cfg(feature = "daemon-integration")]\n';
  const write = (name, text) => writeFileSync(join(directory, name), text);
  try {
    for (const name of ['common', 'one']) {
      mkdirSync(join(directory, name), { recursive: true });
    }
    write('../Cargo.toml', '[features]\ndaemon-integration = []\n');
    write('common/mod.rs', `${gate}pub mod daemon;\n`);
    write('plain.rs', 'mod common;\n');
    write(
      'one.rs',
      `mod common;\n${gate}#[path = "one/installed.rs"]\nmod installed;\n${gate}mod second;\n`,
    );
    assert.deepEqual(consoleDaemonTests(url), [
      { target: 'one', filters: ['installed::', 'second::'] },
    ]);
    for (const [name, text] of [
      ['two.rs', `${gate}#[gpui::test]\nasync fn alone() {}\n`],
      ['two.rs', '#[cfg(all(unix, feature = "daemon-integration"))]\nmod installed;\n'],
      ['one/deeper.rs', `${gate}mod more;\n`],
      ['two.rs', '#[cfg(feature = /* Starts a daemon. */ "daemon-integration")]\nmod installed;\n'],
      ['two.rs', '#[cfg(feature="daemon-integration")]\nmod installed;\n'],
    ]) {
      write(name, text);
      assert.throws(() => consoleDaemonTests(url), new RegExp(name), text);
      rmSync(join(directory, name));
    }
    write(
      '../Cargo.toml',
      '[[test]]\nname = "network"\npath = "tests/network/main.rs"\nrequired-features = ["daemon-integration"]\n',
    );
    assert.throws(() => consoleDaemonTests(url), /Cargo\.toml/);
  } finally {
    rmSync(root, { recursive: true });
  }
});

test('the parts of a divided suite run every test once', () => {
  const names = ['c', 'a', 'e', 'b', 'd'];
  const parts = [1, 2, 3].map((shard) => ownTests(names, [shard, 3]));
  assert.deepEqual(parts, [['a', 'd'], ['b', 'e'], ['c']]);
  assert.deepEqual(
    [
      { kind: ['lib'], name: 'x' },
      { kind: ['bin'], name: 'x' },
      { kind: ['test'], name: 'x' },
    ].map(targetFlag),
    [['--lib'], ['--bin', 'x'], ['--test', 'x']],
  );
  assert.deepEqual(
    splitTargets([
      'test',
      '-p',
      'a',
      '--features',
      'b',
      '--lib',
      '--test',
      'one',
      '--test=two',
      '--bins',
    ]),
    { common: ['test', '-p', 'a', '--features', 'b'], selected: true },
  );
  assert.deepEqual(splitTargets(['test', '-p', 'a']), {
    common: ['test', '-p', 'a'],
    selected: false,
  });
});

test('test results name each failure and notice a program that stopped', () => {
  assert.deepEqual(parseTests(failing('a::b', 'c')), {
    passed: 3,
    failed: ['a::b', 'c'],
    complete: true,
  });
  // A test that starts its own program again leaves a second result in the output.
  assert.deepEqual(parseTests(passing(1) + passing(58)), {
    passed: 58,
    failed: [],
    complete: true,
  });
  assert.deepEqual(parseTests(failing('child') + failing('parent')).failed, ['parent']);
  assert.deepEqual(parseTests('running 3 tests\ntest a ... ok\n'), {
    passed: 0,
    failed: [],
    complete: false,
  });
  assert.deepEqual(
    parseTests(
      'ℹ pass 12\nℹ fail 1\n\n✖ failing tests:\n\ntest at a.mjs:1:1\n✖ keeps (all) names (12.5ms)\n  Error\n',
    ).failed,
    ['keeps (all) names'],
  );
});

test('a failed test runs five more times and never counts as a clean pass', async () => {
  const check = cargo('test', '-p', 'canaveral-volume', '--locked');
  const play = (...answers) => {
    const calls = [];
    return {
      calls,
      run: async (command, args) => {
        calls.push(args);
        return answers[Math.min(calls.length, answers.length) - 1];
      },
    };
  };
  const built = { ok: true, output: '' };
  const pass = { ok: true, output: passing(1) };
  const fail = { ok: false, output: failing('slow') };
  const own = ['test', '-p', 'canaveral-volume', '--locked', '--lib'];
  const names = ['a', 'b', 'c', 'slow'];
  const go = (played, programs = [{ args: own, names }]) =>
    quiet(() => runCheck(check, played.run, () => programs));
  const flaky = play(built, fail, pass);
  const repeated = await go(flaky);
  assert.deepEqual(
    [repeated.status, repeated.tests, repeated.failed],
    ['repeated', 4, [{ name: 'slow', passed: 5, runs: 5 }]],
  );
  assert.equal(flaky.calls.length, 7);
  assert.deepEqual(flaky.calls[1], [...own, '--', '--exact', ...names]);
  assert.deepEqual(flaky.calls[2], [...own, '--', '--exact', 'slow']);
  const broken = await go(play(built, fail, pass, pass, fail, pass));
  assert.deepEqual([broken.status, broken.failed[0].passed], ['failed', 4]);
  const absent = await go(play(built, fail, { ok: true, output: passing(0) }));
  assert.equal(absent.status, 'failed', 'a repeat that ran nothing proves nothing');
  // Repeats settle a failed test, never a program that stopped or skipped some.
  const programs = [
    { args: own, names },
    { args: [...own.slice(0, -1), '--test', 'other'], names: ['x'] },
  ];
  const crashed = await go(
    play(built, fail, { ok: false, output: 'running 1 test\n' }, pass),
    programs,
  );
  assert.deepEqual(
    [crashed.status, crashed.failed[0].passed, crashed.note],
    ['failed', 5, '--test other stopped without a full result'],
  );
  const short = await go(play(built, { ok: true, output: passing(3) }));
  assert.deepEqual([short.status, short.note], ['failed', '--lib ran 3 of 4 tests']);
  assert.equal((await go(play(built), [])).status, 'failed');
  const uncompiled = await go(play({ ok: false, output: 'error[E0425]: cannot find value\n' }));
  assert.deepEqual(
    [uncompiled.status, uncompiled.note],
    ['failed', 'does not compile: error[E0425]: cannot find value'],
  );
});

test('native suites run the steps of the developer list on a machine of their own', async () => {
  const suites = parse(readFileSync(new URL('local-suites.yaml', import.meta.url), 'utf8'));
  const groups = nativeGroups(Object.keys(suites), suites, skippedTests);
  assert.deepEqual(
    groups.map((group) => group.id),
    [
      'foundation',
      'vm-linux',
      'vm-firecracker',
      'host-executor-native',
      'host-executor-vm',
      'linux-https-wire',
      'linux-mesh-wire',
      'restore-linux',
      'container-native',
      'project-network-native',
      'microvm-native',
      'storage-native',
      'vm-linux-arm',
      'host-executor-native-arm',
      'linux-https-wire-arm',
      'linux-mesh-wire-arm',
      'container-native-arm',
      'project-network-native-arm',
      'storage-native-arm',
    ].map((name) => `native-${name}`),
  );
  for (const { id, name, cache, checks, arm } of groups) {
    assert.equal(arm === true, id.endsWith('-arm'), id);
    if (!arm) {
      continue;
    }
    const other = groups.find((group) => group.id === id.replace(/-arm$/, ''));
    assert.deepEqual([checks, cache], [other.checks, ''], id);
    assert.notEqual(name, other.name);
  }
  for (const { id, checks } of groups.filter((group) => !group.arm)) {
    const { platforms, steps } = suites[id.replace('native-', 'core/')];
    assert.ok(platforms.includes('ubuntu-24.04'), id);
    const own = steps.filter((step) =>
      id === 'native-foundation'
        ? step.platform === 'Linux' || /_smoke\b/.test(step.run)
        : !step.platform || step.platform === 'Linux',
    );
    const fixture =
      id === 'native-vm-firecracker'
        ? [['GITHUB_ENV="$RUNNER_TEMP/fixture.env" bash tools/ci/build-firecracker-fixture.sh', {}]]
        : [];
    const before = fixture.length > 0 ? 'set -a\n. "$RUNNER_TEMP/fixture.env"\nset +a\n' : '';
    assert.deepEqual(
      checks.map((check) => [check.args.at(-1), check.env]),
      [...fixture, ...own.map((step) => [before + step.run, step.env ?? {}])],
      id,
    );
  }
  assert.ok(skippedTests.length);
  for (const name of skippedTests) {
    assert.equal(
      groups.flatMap((group) => group.checks).filter((check) => check.args.at(-1).includes(name))
        .length,
      1,
      name,
    );
  }
  assert.deepEqual(
    nativeGroups(['core/sdk', 'core/vm-linux'], suites, skippedTests).map((group) => group.id),
    ['native-vm-linux', 'native-vm-linux-arm'],
  );
  assert.deepEqual(
    partialSuites(['core/foundation', 'core/sdk', 'core/vm-linux', 'core/microvm-native']),
    ['core/foundation', 'core/sdk', 'core/microvm-native'],
  );
  const [check] = groups[1].checks;
  const program = (result) => `\nrunning 4 tests\n${result}`;
  const run = (ok, output) =>
    runCheck(check, async (command, args, directory, silent, env) => {
      assert.deepEqual([command, env], ['bash', { CANAVERAL_REQUIRE_SWTPM: '1' }]);
      return { ok, output };
    });
  const failed = await run(false, program(failing('one')) + program(passing(4)));
  assert.deepEqual([failed.status, failed.tests, failed.failed], ['failed', 8, [{ name: 'one' }]]);
  const stopped = await run(false, program(passing(4)) + program(''));
  assert.deepEqual([stopped.status, stopped.note], ['failed', 'see the log']);
  assert.equal((await run(true, program(passing(4)))).status, 'passed');
});

test('the summary fails on missing results and says when tests were repeated', () => {
  const checks = [cargo('test', '-p', 'one'), cargo('clippy', '-p', 'two')];
  const plan = { base: 'b', head: 'h', groups: [{ id: 'one', name: 'One', checks }] };
  const result = (step, extra) => ({
    step,
    status: 'passed',
    seconds: 65,
    tests: null,
    failed: [],
    note: '',
    ...extra,
  });
  const both = (extra) => [
    {
      id: 'one',
      results: [result('cargo test -p one', { tests: 9, ...extra }), result('cargo clippy -p two')],
    },
  ];
  assert.equal(summarize(plan, both(), 1).status, 'passed');
  assert.doesNotMatch(summarize({ ...plan, partial: [] }, both(), 1).text, /in full/);
  assert.match(
    summarize({ ...plan, partial: ['core/sdk', 'core/mcp'] }, both(), 1).text,
    /did not run in full: `core\/sdk`, `core\/mcp`\./,
  );
  const repeated = summarize(
    plan,
    both({ status: 'repeated', failed: [{ name: 'slow', passed: 5, runs: 5 }] }),
    600,
  );
  assert.equal(repeated.status, 'passed with repeats');
  assert.match(
    repeated.text,
    /\| One \| `cargo test -p one` \| 1:05 \| passed on repeat \| 9 \| `slow` \(repeat: 5 of 5 passed\) \|/,
  );
  assert.equal(summarize(plan, both({ status: 'failed', note: 'a | b' }), 1).status, 'failed');
  for (const files of [[], [{ id: 'one', results: [result('cargo test -p one')] }]]) {
    const { status, text } = summarize(plan, files, 1);
    assert.equal(status, 'failed');
    assert.match(text, /`cargo clippy -p two` \| 0:00 \| \*\*failed\*\* \|  \| did not finish/);
  }
  assert.equal(summarize({ ...plan, groups: [] }, [], 1).status, 'failed');
});

test('the round can cost nothing and reaches no key or shared cache', () => {
  const source = readFileSync(
    new URL('../../.github/workflows/round.yaml', import.meta.url),
    'utf8',
  );
  const { on: events, permissions, jobs } = parse(source);
  assert.deepEqual(events, { push: { branches: ['check/**'] }, workflow_dispatch: null });
  assert.deepEqual(permissions, { contents: 'read' });
  assert.doesNotMatch(source, /secrets|github\.token|cache\/save|mode: save|actions\/cache@/);
  for (const [name, job] of Object.entries(jobs)) {
    // An absent visibility is not 'public', so an event without one runs nothing.
    assert.ok(
      job.if.split(' && ').includes("github.event.repository.visibility == 'public'") &&
        !job.if.includes('||'),
      name,
    );
    assert.equal(job['runs-on'], name === 'arm' ? 'ubuntu-24.04-arm' : 'ubuntu-24.04', name);
    assert.ok(job['timeout-minutes'] <= 45, name);
    assert.equal(job.permissions, undefined, name);
    for (const step of job.steps) {
      if (step.uses?.startsWith('actions/upload-artifact@')) {
        assert.ok(step.with['retention-days'] <= 3, name);
      }
    }
  }
});
