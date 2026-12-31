// The shared test round: every check that `check:stack` plans for a commit, split
// over hosted machines. .github/workflows/round.yaml runs `plan` once, `run` in
// each job and `summary` at the end.
import { execFileSync, spawn } from 'node:child_process';
import { appendFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const consoleDir = 'src/apps/console';
const repeats = 5;
// More failures than this are a broken change, not a test that depends on load.
const mostRepeated = 20;

// How many jobs share the tests of one crate. The rest go by group.
const shards = {
  canaverald: 8,
  'canaveral-store': 4,
  'canaveral-cli': 1,
  'canaveral-supervisor': 1,
  'canaveral-domain': 1,
};
const consoleShards = 4;
const crateGroups = {
  sdk: [
    'canaveral-sdk',
    'canaveral-sdk-codegen',
    'canaveral-stack',
    'canaveral-api',
    'canaveral-api-gen',
    'canaveral-contract-probe',
  ],
  machines: [
    'canaveral-vm',
    'canaveral-boot-bundle',
    'canaveral-agent',
    'canaveral-agent-protocol',
    'canaveral-capability',
    'canaveral-mobile',
    'canaveral-mobile-control',
    'canaveral-mobile-native',
    'canaveral-apple-native',
  ],
  hosts: [
    'canaveral-container',
    'canaveral-network',
    'canaveral-mesh',
    'canaveral-volume',
    'canaveral-image-cache',
    'canaveral-install',
  ],
};
// The suites of local-suites.yaml that need root, network namespaces, KVM or a
// container runtime, with the packages each needs beside those of the image.
// Every suite has a machine of its own, which is thrown away afterwards. Those
// with `arm` run on an ARM64 machine as well. These have no KVM.
const nativeSuites = {
  // The daemon's own jobs run most of this suite. These are its steps for Linux
  // alone and those of the tests that the plan skips.
  'core/foundation': {
    packages: ['openssh-server', 'qemu-system-x86'],
    only: (step, skipped) =>
      step.platform === 'Linux' || skipped.some((name) => step.run.includes(name)),
  },
  'core/vm-linux': { packages: ['swtpm', 'swtpm-tools'], arm: true },
  'core/vm-firecracker': { packages: [], fixture: 'tools/ci/build-firecracker-fixture.sh' },
  'core/host-executor-native': { packages: ['conntrack', 'nftables'], arm: true },
  'core/host-executor-vm': { packages: ['conntrack', 'nftables'] },
  'core/linux-https-wire': { packages: ['conntrack', 'nftables'], arm: true },
  'core/linux-mesh-wire': { packages: ['tcpdump', 'wireguard-tools', 'xxd'], arm: true },
  'core/restore-linux': { packages: ['conntrack', 'jq', 'nftables'] },
  'core/container-native': { packages: [], arm: true },
  'core/project-network-native': {
    packages: ['conntrack', 'iputils-arping', 'iputils-ping', 'nftables', 'tcpdump'],
    arm: true,
  },
  // Its other half needs an ARM64 machine with KVM.
  'core/microvm-native': { packages: ['e2fsprogs'], partial: true },
  'core/storage-native': { packages: ['btrfs-progs', 'jq', 'xfsprogs'], arm: true },
};

// Suites that the change selects and that no job runs from start to end.
export const partialSuites = (selected) =>
  selected.filter((id) => !nativeSuites[id] || nativeSuites[id].only || nativeSuites[id].partial);

// A fixture hands its settings to the steps after it, as a workflow step does.
const settings = '"$RUNNER_TEMP/fixture.env"';
const bash = (run, step = {}) => ({
  command: 'bash',
  args: ['-euo', 'pipefail', '-c', run],
  directory: step['working-directory'] ?? '.',
  env: step.env ?? {},
});

export function nativeGroups(selected, suites, skipped) {
  const groups = Object.entries(nativeSuites)
    .filter(([id]) => selected.includes(id) && suites[id])
    .map(([id, { packages, fixture, only = () => true }]) => ({
      id: id.replace('core/', 'native-'),
      name: `Native: ${id.replace('core/', '')}`,
      cache: 'daemon-binary',
      tools: true,
      packages,
      prepare: [],
      checks: [
        ...(fixture ? [bash(`GITHUB_ENV=${settings} bash ${fixture}`)] : []),
        ...suites[id].steps
          .filter((step) => (!step.platform || step.platform === 'Linux') && only(step, skipped))
          .map((step) =>
            bash(fixture ? `set -a\n. ${settings}\nset +a\n${step.run}` : step.run, step),
          ),
      ],
    }));
  const arm = groups
    .filter(({ id }) => nativeSuites[id.replace('native-', 'core/')].arm)
    .map((group) => ({
      ...group,
      id: `${group.id}-arm`,
      name: group.name.replace('Native', 'Native on ARM64'),
      cache: '',
      arm: true,
    }));
  return [...groups, ...arm];
}

// The name alone, so that no other way to write the condition goes unnoticed.
const daemonFeature = '"daemon-integration"';
const daemonModule =
  /^#\[cfg\(feature = "daemon-integration"\)\]\n(?:#\[path = "[^"]+"\]\n)?mod (\w+);/gm;

/**
 * The Console's test programs with tests that start a real daemon, each with the
 * modules that hold those. A use of the feature that this can't follow is an
 * error, because its tests would run nowhere. `common` holds only helpers.
 */
export function consoleDaemonTests(
  directory = new URL(`../../${consoleDir}/tests/`, import.meta.url),
) {
  if (readFileSync(new URL('../Cargo.toml', directory), 'utf8').includes(daemonFeature)) {
    throw new Error(
      `${consoleDir}/Cargo.toml requires the feature daemon-integration for a test program of its own, so the round can't run it`,
    );
  }
  const files = readdirSync(directory, { recursive: true })
    .map((name) => name.replaceAll('\\', '/'))
    .filter((name) => name.endsWith('.rs') && !name.startsWith('common/'))
    .toSorted();
  return files.flatMap((name) => {
    const source = readFileSync(new URL(name, directory), 'utf8');
    const uses = source.split(daemonFeature).length - 1;
    const modules = name.includes('/')
      ? []
      : [...source.matchAll(daemonModule)].map((match) => match[1]);
    if (modules.length !== uses) {
      throw new Error(
        `${consoleDir}/tests/${name} uses the feature daemon-integration outside a module at the top of a test program, so the round can't run it`,
      );
    }
    return modules.length > 0
      ? [{ target: name.slice(0, -'.rs'.length), filters: modules.map((module) => `${module}::`) }]
      : [];
  });
}

/**
 * The map against the Console's compiled tests, and its tests against a real
 * daemon. Both need the feature `daemon-integration`, which the divided Console
 * tests leave out. The map's check allows no time to compile, so that comes first.
 */
export function consoleCoverage(selected, suites) {
  if (!selected.includes('core/console')) {
    return [];
  }
  const { steps } = suites['core/console'];
  const tests = steps.find((step) => step.run.startsWith('cargo test '));
  const daemon = steps.find((step) => step.run.startsWith('cargo build '));
  return [
    {
      id: 'console-coverage',
      name: 'Console coverage map and real daemon',
      cache: 'daemon-binary',
      console: true,
      tools: true,
      // The job has installed the Console's own toolchain. The daemon needs that of the core.
      prepare: [
        bash('tools/ci/retry.sh rustup toolchain install'),
        bash(daemon.run),
        bash(`${tests.run} --no-run`, { 'working-directory': tests['working-directory'] }),
      ],
      // One check for each program, because a check without any test fails.
      checks: [
        bash(steps.at(-1).run),
        ...consoleDaemonTests().map(({ target, filters }) => ({
          command: 'cargo',
          args: [...tests.run.split(' ').slice(1), `--test=${target}`, '--', ...filters],
          directory: tests['working-directory'],
          env: tests.env,
        })),
      ],
    },
  ];
}

// These tests start programs that the plan builds first.
const startsPrograms = new Set(['canaverald', 'canaveral-cli', 'canaveral-domain-access']);

const packageOf = (args) => args[args.indexOf('-p') + 1];

export function groupChecks(checks) {
  const groups = new Map();
  const add = (id, name, check, extra = {}) => {
    if (!groups.has(id)) {
      groups.set(id, { id, name, cache: '', prepare: [], checks: [], ...extra });
    }
    groups.get(id).checks.push(check);
  };
  const builds = checks.filter((check) => check.command === 'cargo' && check.args[0] === 'build');
  for (const check of checks) {
    const { command, args, directory } = check;
    if (builds.includes(check)) {
      continue;
    }
    const kind = command === 'cargo' ? args[0] : 'tool';
    if (directory === consoleDir) {
      if (kind === 'test') {
        const targets = args.filter((arg) => arg.startsWith('--test='));
        const rest = args.filter(
          (arg) => !arg.startsWith('--test=') && arg !== '--lib' && arg !== '--bins',
        );
        for (let shard = 0; shard < consoleShards; shard++) {
          const own = targets.filter((_, index) => index % consoleShards === shard);
          if (shard === 0) {
            own.unshift(...args.filter((arg) => arg === '--lib' || arg === '--bins'));
          }
          if (own.length > 0) {
            add(
              `console-tests-${shard + 1}`,
              `Console tests ${shard + 1}/${consoleShards}`,
              { command, args: [...rest, ...own], directory },
              { console: true },
            );
          }
        }
      } else {
        add('console-lint', 'Console format, Clippy and policy', check, {
          console: true,
          tools: true,
        });
      }
    } else if (kind === 'clippy') {
      const daemon = [
        'canaverald',
        'canaveral-cli',
        'canaveral-install',
        'canaveral-domain-access',
        'canaveral-api',
      ].includes(packageOf(args));
      add(
        daemon ? 'clippy-daemon' : 'clippy-crates',
        daemon ? 'Clippy: daemon and CLI' : 'Clippy: other crates',
        check,
        { cache: daemon ? 'daemon-default' : 'domain-store-all-features' },
      );
    } else if (kind === 'test') {
      const name = packageOf(args);
      const prepare = startsPrograms.has(name) ? builds : [];
      const count = shards[name];
      const cache = name === 'canaveral-store' ? 'domain-store-all-features' : 'daemon-binary';
      if (count) {
        for (let shard = 1; shard <= count; shard++) {
          add(
            count === 1 ? name : `${name}-${shard}`,
            count === 1 ? `Tests: ${name}` : `Tests: ${name} ${shard}/${count}`,
            count === 1 ? check : { ...check, shard: [shard, count] },
            { prepare, cache },
          );
        }
      } else {
        const group =
          Object.keys(crateGroups).find((id) => crateGroups[id].includes(name)) ?? 'domain';
        add(`crates-${group}`, `Tests: ${group} crates`, check, { cache });
        if (prepare.length > 0) {
          groups.get(`crates-${group}`).prepare = prepare;
        }
      }
    } else if (args[0] === '--test') {
      add('tool-tests', 'Tests of the repository tools', check, { tools: true });
    } else {
      add('policy', 'Repository rules', check, { tools: true, cache: 'daemon-default' });
    }
  }
  return [...groups.values()];
}

// Hosted machines start without a dependency or advisory cache, so nothing may
// ask for offline work, and each has its own path to Node.
const portable = (check) => ({
  ...check,
  command: check.command === process.execPath ? 'node' : check.command,
  args: check.command === 'cargo' ? check.args.filter((arg) => arg !== '--offline') : check.args,
});

const label = ({ command, args, directory, shard }) => {
  const files = args.filter((arg) => arg.endsWith('.test.mjs')).length;
  if (command === 'bash') {
    return (
      args
        .at(-1)
        .split('\n')
        .find((line) => !/^\s*(?:[({#:]|\. |\[\[|set )/.test(line))
        .trim() + (args.at(-1).includes('\n') ? ' …' : '')
    );
  }
  let shown = args;
  if (args[0] === '--test' && files > 3) {
    shown = ['--test', `(${files} files)`];
  } else if (
    args.includes('--bins') ||
    args.filter((arg) => arg.startsWith('--test=')).length > 3
  ) {
    shown = args.map((arg) => arg.replace('--test=', ''));
  }
  return (
    (directory === '.' ? '' : `[${directory}] `) +
    [command, ...shown.filter((arg) => arg !== '--locked')].join(' ') +
    (shard ? ` (part ${shard.join(' of ')})` : '')
  );
};

// Reads the output of one test program. Some tests start their own program again,
// which prints a result of its own, so only the last one counts.
export function parseTests(output) {
  const result = [
    ...output.matchAll(/^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed;/gm),
  ].at(-1);
  if (result) {
    const list = [...output.matchAll(/^failures:\n((?: {4}\S.*\n)+)\ntest result: FAILED/gm)].at(
      -1,
    );
    const failed = Number(result[2])
      ? (list?.[1]
          .trimEnd()
          .split('\n')
          .map((line) => line.trim()) ?? [])
      : [];
    return { passed: Number(result[1]), failed, complete: failed.length === Number(result[2]) };
  }
  const node = /^ℹ pass (\d+)$/m.exec(output);
  const names = output.split(/^✖ failing tests:$/m)[1] ?? '';
  return {
    passed: Number(node?.[1] ?? 0),
    failed: [...names.matchAll(/^✖ (.+?) \([\d.]+ms\)$/gm)].map((match) => match[1]),
    complete: false,
  };
}

// A native suite is a script that can run several test programs.
const parseScript = (output) =>
  output
    .split(/^running \d+ tests?$/m)
    .slice(1)
    .map(parseTests)
    .reduce(
      (all, tests) => ({
        passed: all.passed + tests.passed,
        failed: [...all.failed, ...tests.failed],
      }),
      { passed: 0, failed: [] },
    );

// A suite names files of the checkout by $REPO_ROOT, which differs per machine.
export const expand = (env) =>
  Object.fromEntries(
    Object.entries(env).map(([name, value]) => [
      name,
      value.replaceAll('$REPO_ROOT', process.cwd()),
    ]),
  );

function execute(command, args, directory, quiet = false, env = {}) {
  return new Promise((done) => {
    const child = spawn(command, args, {
      cwd: resolve(directory),
      env: { ...process.env, ...expand(env) },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    // Kept apart, so that a message can't land inside the list of failed tests.
    const text = { stdout: '', stderr: '' };
    for (const name of ['stdout', 'stderr']) {
      child[name].setEncoding('utf8');
      child[name].on('data', (part) => {
        text[name] += part;
        if (!quiet) {
          process.stdout.write(part);
        }
      });
    }
    child.on('error', (error) => done({ ok: false, output: `error: ${error.message}\n` }));
    child.on('close', (status) =>
      done({ ok: status === 0, output: `${text.stdout}\n${text.stderr}` }),
    );
  });
}

const splitArgs = (args) => {
  const at = args.indexOf('--');
  return at < 0 ? [args, []] : [args.slice(0, at), args.slice(at + 1)];
};

// Every shard sorts the same compiled list, so together they run each test once.
export const ownTests = (names, [shard, count]) =>
  [...names].toSorted().filter((_, index) => index % count === shard - 1);

export function splitTargets(args) {
  const common = [];
  for (let index = 0; index < args.length; index++) {
    if (args[index] === '--test') {
      index += 1;
    } else if (!/^--(?:lib|bins|test=.+)$/.test(args[index])) {
      common.push(args[index]);
    }
  }
  return { common, selected: common.length < args.length };
}

export function targetFlag({ kind, name }) {
  if (kind.includes('test')) {
    return ['--test', name];
  }
  return kind.includes('bin') ? ['--bin', name] : ['--lib'];
}

// Each compiled test program runs on its own, so a failure always belongs to one.
function testRuns(messages, args, testArgs, directory, shard) {
  const list = (executable, extra = []) =>
    execFileSync(executable, ['--list', '--format', 'terse', ...extra, ...testArgs], {
      cwd: resolve(directory),
      encoding: 'utf8',
      maxBuffer: 64 * 1024 * 1024,
    })
      .split('\n')
      .filter((line) => line.endsWith(': test'))
      .map((line) => line.slice(0, -': test'.length));
  const { common, selected } = splitTargets(args);
  const runs = [];
  let library = false;
  for (const line of messages.split('\n').filter((text) => text.startsWith('{'))) {
    const artifact = JSON.parse(line);
    if (artifact.reason !== 'compiler-artifact' || !artifact.executable || !artifact.profile.test) {
      continue;
    }
    const target = targetFlag(artifact.target);
    library ||= target[0] === '--lib';
    const ignored = new Set(list(artifact.executable, ['--ignored']));
    const names = ownTests(
      list(artifact.executable).filter((name) => !ignored.has(name)),
      shard,
    );
    if (names.length > 0) {
      runs.push({ args: [...common, ...target], names });
    }
  }
  // Cargo also runs the examples in the documentation when nothing is selected.
  if (library && !selected && shard[0] === 1) {
    runs.push({ args: [...common, '--doc'], names: null });
  }
  return runs;
}

const firstErrors = (output) =>
  [
    ...new Set(
      [...output.matchAll(/^(?:error(?:\[\w+\])?:|Error:|not ok) .+$/gm)].map((match) => match[0]),
    ),
  ].slice(0, 3);

export async function runCheck(check, run = execute, divide = testRuns) {
  const { command, args, directory, shard } = check;
  const start = Date.now();
  const result = { step: label(check), status: 'passed', tests: null, failed: [], note: '' };
  const finish = () => ({ ...result, seconds: Math.round((Date.now() - start) / 1000) });
  if (command !== 'cargo' || args[0] !== 'test') {
    const { ok, output } = await run(command, args, directory, false, check.env);
    const tests = command === 'bash' ? parseScript(output) : parseTests(output);
    if (args[0] === '--test' || (command === 'bash' && tests.passed + tests.failed.length)) {
      Object.assign(result, {
        tests: tests.passed + tests.failed.length,
        failed: tests.failed.map((name) => ({ name })),
      });
    }
    if (!ok) {
      Object.assign(result, {
        status: 'failed',
        note: tests.failed.length > 0 ? '' : firstErrors(output).join('; ') || 'see the log',
      });
    }
    return finish();
  }
  const [cargoArgs, testArgs] = splitArgs(args);
  // Compile first, so that no test shares the machine with the compiler.
  const built = await run(
    command,
    [...cargoArgs, '--no-run', '--message-format=json-render-diagnostics'],
    directory,
    true,
    check.env,
  );
  if (!built.ok) {
    process.stdout.write(
      built.output
        .split('\n')
        .filter((line) => !line.startsWith('{'))
        .join('\n'),
    );
    Object.assign(result, {
      status: 'failed',
      note: `does not compile: ${firstErrors(built.output).join('; ')}`,
    });
    return finish();
  }
  const runs = divide(built.output, cargoArgs, testArgs, directory, shard ?? [1, 1]);
  result.tests = 0;
  const program = (own) =>
    own.slice(own.includes('--lib') || own.includes('--doc') ? -1 : -2).join(' ');
  const broken = runs.length > 0 ? [] : ['Cargo listed no tests'];
  for (const { args: own, names } of runs) {
    const { ok, output } = await run(
      command,
      [...own, '--', ...(names ? ['--exact', ...names] : testArgs)],
      directory,
      false,
      check.env,
    );
    const tests = parseTests(output);
    const count = tests.passed + tests.failed.length;
    result.tests += count;
    // A program that crashed reports no result, so repeating tests can't settle it.
    if (ok === tests.failed.length > 0 || !tests.complete) {
      broken.push(`${program(own)} stopped without a full result`);
    } else if (names && count !== names.length) {
      broken.push(`${program(own)} ran ${count} of ${names.length} tests`);
    }
    result.failed.push(...tests.failed.map((name) => ({ name, args: own })));
  }
  if (result.failed.length > 0) {
    result.status = 'failed';
  }
  if (result.failed.length > 0 && result.failed.length <= mostRepeated) {
    for (const failure of result.failed) {
      failure.passed = 0;
      failure.runs = repeats;
      for (let count = 0; count < repeats; count++) {
        const { ok, output } = await run(
          command,
          [...failure.args, '--', '--exact', failure.name],
          directory,
          false,
          check.env,
        );
        if (ok && parseTests(output).passed === 1) {
          failure.passed += 1;
        }
      }
    }
    if (result.failed.every((failure) => failure.passed === repeats)) {
      result.status = 'repeated';
    }
  }
  if (broken.length > 0) {
    Object.assign(result, { status: 'failed', note: [...new Set(broken)].join('; ') });
  }
  for (const failure of result.failed) {
    delete failure.args;
  }
  return finish();
}

async function runGroup(group, file) {
  const results = [];
  const save = () => {
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, JSON.stringify({ id: group.id, results }));
  };
  save();
  for (const [index, check] of [...group.prepare, ...group.checks].entries()) {
    console.log(`::group::${label(check)}`);
    const result = await runCheck(check);
    console.log('::endgroup::');
    console.log(`${result.status}: ${result.step} (${result.seconds} s)`);
    // Preparation is part of other steps, and only worth a row when it breaks.
    if (index >= group.prepare.length || result.status !== 'passed') {
      results.push(result);
    }
    save();
  }
  return results.some((result) => result.status === 'failed') ? 1 : 0;
}

const minutes = (seconds) => `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
const cell = (text) => text.replaceAll('|', '\\|').replaceAll('\n', ' ').replaceAll('<', '&lt;');
const words = { passed: 'passed', repeated: 'passed on repeat', failed: '**failed**' };

export function summarize(plan, files, seconds) {
  const rows = plan.groups.flatMap((group) => {
    const results = files.find((file) => file.id === group.id)?.results ?? [];
    const planned = group.checks.map(label);
    const missing = planned
      .filter((step) => !results.some((result) => result.step === step))
      .map((step) => ({
        step,
        seconds: 0,
        status: 'failed',
        tests: null,
        failed: [],
        note: 'did not finish',
      }));
    return [...results, ...missing].map((result) => ({ ...result, group: group.name }));
  });
  let status = 'failed';
  if (rows.length > 0 && rows.every((row) => row.status !== 'failed')) {
    status = rows.some((row) => row.status === 'repeated') ? 'passed with repeats' : 'passed';
  }
  const failures = (row) =>
    [
      ...row.failed.map(
        ({ name, passed, runs }) =>
          `\`${name}\`${runs ? ` (repeat: ${passed} of ${runs} passed)` : ''}`,
      ),
      row.note,
    ]
      .filter(Boolean)
      .map(cell)
      .join('<br>');
  const tests = rows.reduce((total, row) => total + (row.tests ?? 0), 0);
  const order = ['failed', 'repeated', 'passed'];
  const table = [...rows]
    .toSorted((a, b) => order.indexOf(a.status) - order.indexOf(b.status) || b.seconds - a.seconds)
    .map(
      (row) =>
        `| ${row.group} | \`${cell(row.step)}\` | ${minutes(row.seconds)} | ${words[row.status]} | ${row.tests ?? ''} | ${failures(row)} |`,
    );
  const text = [
    `## Test round: ${status}`,
    '',
    `Commit \`${plan.head}\`, planned from \`${plan.base}\`. ${rows.length} steps, ${tests} tests, ${minutes(seconds)} from start to end, on GitHub's ubuntu-24.04 (x86-64)${plan.groups.some((group) => group.arm) ? ' and ubuntu-24.04-arm' : ''}.`,
    '',
    ...(status === 'passed with repeats'
      ? [
          'Tests in the rows "passed on repeat" failed the first time and then passed every repeat. They depend on the load of the machine and need a fix.',
          '',
        ]
      : []),
    ...(plan.partial?.length
      ? [
          `The change also selects these suites of \`tools/ci/local-suites.yaml\`, which this round did not run in full: ${plan.partial.map((id) => `\`${id}\``).join(', ')}.`,
          '',
        ]
      : []),
    '| Job | Step | Time | Result | Tests | Failed tests |',
    '| --- | --- | ---: | --- | ---: | --- |',
    ...table,
    '',
  ].join('\n');
  return { status, text };
}

async function plan() {
  const [{ planChecks, skippedTests }, { parse }] = await Promise.all([
    import('./check-stack.mjs'),
    import('yaml'),
  ]);
  const git = (...args) => execFileSync('git', args, { encoding: 'utf8' }).trim();
  const head = git('rev-parse', 'HEAD');
  const base = git('merge-base', 'refs/remotes/origin/main', head);
  const { checks, suites } = planChecks(process.cwd(), base, head);
  const steps = parse(readFileSync('tools/ci/local-suites.yaml', 'utf8'));
  const groups = [
    ...groupChecks(checks.map(portable)),
    ...consoleCoverage(suites, steps),
    ...nativeGroups(suites, steps, skippedTests),
  ];
  return {
    base,
    head,
    started: Math.floor(Date.now() / 1000),
    partial: partialSuites(suites),
    groups,
  };
}

async function main([mode, ...args]) {
  if (mode === 'plan') {
    const round = await plan();
    for (const group of round.groups) {
      console.log([group.name, ...group.checks.map((check) => `  ${label(check)}`)].join('\n'));
    }
    const matrix = (arm) =>
      round.groups
        .filter((group) => (group.arm === true) === arm)
        .map((group) => ({
          id: group.id,
          name: group.name,
          cache: group.cache,
          tools: group.tools === true,
          console: group.console === true,
          packages: (group.packages ?? []).join(' '),
          group: JSON.stringify(group),
        }));
    if (process.env.GITHUB_OUTPUT) {
      appendFileSync(
        process.env.GITHUB_OUTPUT,
        `round=${JSON.stringify(round)}\nmatrix=${JSON.stringify(matrix(false))}\narm=${JSON.stringify(matrix(true))}\n`,
      );
    }
    return 0;
  }
  if (mode === 'run') {
    return runGroup(JSON.parse(process.env.ROUND_GROUP), args[0]);
  }
  if (mode === 'summary') {
    const round = JSON.parse(process.env.ROUND_PLAN);
    const files = readdirSync(args[0])
      .filter((name) => name.endsWith('.json'))
      .map((name) => JSON.parse(readFileSync(join(args[0], name), 'utf8')));
    const { status, text } = summarize(round, files, Math.floor(Date.now() / 1000) - round.started);
    console.log(text);
    if (process.env.GITHUB_STEP_SUMMARY) {
      appendFileSync(process.env.GITHUB_STEP_SUMMARY, text);
    }
    if (status === 'passed with repeats') {
      console.log(
        '::warning title=Passed with repeats::Some tests failed first and passed when repeated. See the summary.',
      );
    }
    return status === 'failed' ? 1 : 0;
  }
  throw new Error('Usage: node tools/ci/round.mjs plan | run <result file> | summary <directory>');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
