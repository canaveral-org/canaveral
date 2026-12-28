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
const shards = { canaverald: 8, 'canaveral-store': 4, 'canaveral-cli': 1, 'canaveral-supervisor': 1, 'canaveral-domain': 1 };
const consoleShards = 4;
const crateGroups = {
  sdk: ['canaveral-sdk', 'canaveral-sdk-codegen', 'canaveral-stack', 'canaveral-api', 'canaveral-api-gen', 'canaveral-contract-probe'],
  machines: ['canaveral-vm', 'canaveral-boot-bundle', 'canaveral-agent', 'canaveral-agent-protocol', 'canaveral-capability',
    'canaveral-mobile', 'canaveral-mobile-native', 'canaveral-apple-native'],
  hosts: ['canaveral-container', 'canaveral-network', 'canaveral-mesh', 'canaveral-volume', 'canaveral-image-cache', 'canaveral-install'],
};
// These tests start programs that the plan builds first.
const startsPrograms = new Set(['canaverald', 'canaveral-cli', 'canaveral-domain-access']);

const packageOf = args => args[args.indexOf('-p') + 1];

export function groupChecks(checks) {
  const groups = new Map();
  const add = (id, name, check, extra = {}) => {
    if (!groups.has(id)) groups.set(id, { id, name, cache: '', prepare: [], checks: [], ...extra });
    groups.get(id).checks.push(check);
  };
  const builds = checks.filter(check => check.command === 'cargo' && check.args[0] === 'build');
  for (const check of checks) {
    const { command, args, directory } = check;
    if (builds.includes(check)) continue;
    const kind = command === 'cargo' ? args[0] : 'tool';
    if (directory === consoleDir) {
      if (kind === 'test') {
        const targets = args.filter(arg => arg.startsWith('--test='));
        const rest = args.filter(arg => !arg.startsWith('--test=') && arg !== '--lib' && arg !== '--bins');
        for (let shard = 0; shard < consoleShards; shard++) {
          const own = targets.filter((_, index) => index % consoleShards === shard);
          if (shard === 0) own.unshift(...args.filter(arg => arg === '--lib' || arg === '--bins'));
          if (own.length) add(`console-tests-${shard + 1}`, `Console tests ${shard + 1}/${consoleShards}`, { command, args: [...rest, ...own], directory }, { console: true });
        }
      } else add('console-lint', 'Console format, Clippy and policy', check, { console: true, tools: true });
    } else if (kind === 'clippy') {
      const daemon = ['canaverald', 'canaveral-cli', 'canaveral-install', 'canaveral-domain-access', 'canaveral-api'].includes(packageOf(args));
      add(daemon ? 'clippy-daemon' : 'clippy-crates', daemon ? 'Clippy: daemon and CLI' : 'Clippy: other crates', check,
        { cache: daemon ? 'daemon-default' : 'domain-store-all-features' });
    } else if (kind === 'test') {
      const name = packageOf(args);
      const prepare = startsPrograms.has(name) ? builds : [];
      const count = shards[name];
      const cache = name === 'canaveral-store' ? 'domain-store-all-features' : 'daemon-default';
      if (count) {
        for (let shard = 1; shard <= count; shard++) {
          add(count === 1 ? name : `${name}-${shard}`, count === 1 ? `Tests: ${name}` : `Tests: ${name} ${shard}/${count}`,
            count === 1 ? check : { ...check, shard: [shard, count] }, { prepare, cache });
        }
      } else {
        const group = Object.keys(crateGroups).find(id => crateGroups[id].includes(name)) ?? 'domain';
        add(`crates-${group}`, `Tests: ${group} crates`, check, { cache });
        if (prepare.length) groups.get(`crates-${group}`).prepare = prepare;
      }
    } else if (args[0] === '--test') {
      add('tool-tests', 'Tests of the repository tools', check, { tools: true });
    } else add('policy', 'Repository rules', check, { tools: true, cache: 'daemon-default' });
  }
  return [...groups.values()];
}

// Hosted machines start without a dependency or advisory cache, so nothing may
// ask for offline work, and each has its own path to Node.
const portable = check => ({
  ...check,
  command: check.command === process.execPath ? 'node' : check.command,
  args: check.command === 'cargo' ? check.args.filter(arg => arg !== '--offline') : check.args,
});

const label = ({ command, args, directory, shard }) => {
  const files = args.filter(arg => arg.endsWith('.test.mjs')).length;
  const shown = args[0] === '--test' && files > 3 ? ['--test', `(${files} files)`]
    : args.includes('--bins') || args.filter(arg => arg.startsWith('--test=')).length > 3 ? args.map(arg => arg.replace('--test=', '')) : args;
  return (directory === '.' ? '' : `[${directory}] `) + [command, ...shown.filter(arg => arg !== '--locked')].join(' ')
    + (shard ? ` (part ${shard.join(' of ')})` : '');
};

export function parseTests(output) {
  const results = [...output.matchAll(/^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored/gm)];
  const sum = index => results.reduce((total, match) => total + Number(match[index]), 0);
  // Cargo names each failed test under the last "failures:" of a target.
  const failed = new Set();
  for (const block of output.split(/^failures:$/m).slice(1)) {
    const names = /^\n((?: {4}\S.*\n)+)\ntest result: FAILED/.exec(block);
    for (const line of names?.[1].trimEnd().split('\n') ?? []) failed.add(line.trim());
  }
  const stopped = new Set([...output.matchAll(/^error: (?:doc)?test failed, to rerun pass (.+)$/gm)].map(match => match[1]));
  const node = /^ℹ pass (\d+)$/m.exec(output);
  if (node) {
    const names = output.split(/^✖ failing tests:$/m)[1] ?? '';
    for (const match of names.matchAll(/^✖ (.+?) \([\d.]+ms\)$/gm)) failed.add(match[1]);
  }
  return {
    passed: sum(2) + Number(node?.[1] ?? 0),
    failed: [...failed],
    // A target that crashed reports no result, so its failure has no test name
    // and can't be settled by repeating tests.
    complete: results.length > 0 && failed.size === sum(3) && stopped.size <= results.filter(match => match[1] === 'FAILED').length,
  };
}

function execute(command, args, directory, quiet = false) {
  return new Promise(done => {
    const child = spawn(command, args, { cwd: resolve(directory), stdio: ['ignore', 'pipe', 'pipe'] });
    // Kept apart, so that a message can't land inside the list of failed tests.
    const text = { stdout: '', stderr: '' };
    for (const name of ['stdout', 'stderr']) {
      child[name].setEncoding('utf8');
      child[name].on('data', part => { text[name] += part; if (!quiet) process.stdout.write(part); });
    }
    child.on('error', error => done({ ok: false, output: 'error: ' + error.message + '\n' }));
    child.on('close', status => done({ ok: status === 0, output: text.stdout + '\n' + text.stderr }));
  });
}

const splitArgs = args => {
  const at = args.indexOf('--');
  return at < 0 ? [args, []] : [args.slice(0, at), args.slice(at + 1)];
};

// Every shard sorts the same compiled list, so together they run each test once.
export const ownTests = (names, [shard, count]) => [...names].sort().filter((_, index) => index % count === shard - 1);

export function targetFlag({ kind, name }) {
  if (kind.includes('test')) return ['--test', name];
  return kind.includes('bin') ? ['--bin', name] : ['--lib'];
}

function shardRuns(messages, cargoArgs, testArgs, directory, shard) {
  const list = (executable, extra = []) => execFileSync(executable, ['--list', '--format', 'terse', ...extra, ...testArgs],
    { cwd: resolve(directory), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 })
    .split('\n').filter(line => line.endsWith(': test')).map(line => line.slice(0, -': test'.length));
  const runs = [];
  for (const line of messages.split('\n').filter(text => text.startsWith('{'))) {
    const artifact = JSON.parse(line);
    if (artifact.reason !== 'compiler-artifact' || !artifact.executable || !artifact.profile.test) continue;
    const ignored = new Set(list(artifact.executable, ['--ignored']));
    const names = ownTests(list(artifact.executable).filter(name => !ignored.has(name)), shard);
    if (names.length) runs.push({ args: [...cargoArgs, ...targetFlag(artifact.target)], names });
  }
  if (!runs.length) throw new Error('Cargo listed no tests to divide');
  if (shard[0] === 1) runs.push({ args: [...cargoArgs, '--doc'], names: [] });
  return runs;
}

const firstErrors = output => [...new Set([...output.matchAll(/^(?:error(?:\[\w+\])?:|Error:|not ok) .+$/gm)].map(match => match[0]))].slice(0, 3);

export async function runCheck(check, run = execute) {
  const { command, args, directory, shard } = check;
  const start = Date.now();
  const result = { step: label(check), status: 'passed', tests: null, failed: [], note: '' };
  const finish = () => ({ ...result, seconds: Math.round((Date.now() - start) / 1000) });
  if (command !== 'cargo' || args[0] !== 'test') {
    const { ok, output } = await run(command, args, directory);
    const tests = parseTests(output);
    if (args[0] === '--test') Object.assign(result, { tests: tests.passed + tests.failed.length, failed: tests.failed.map(name => ({ name })) });
    if (!ok) Object.assign(result, { status: 'failed', note: tests.failed.length ? '' : firstErrors(output).join('; ') || 'see the log' });
    return finish();
  }
  const [cargoArgs, testArgs] = splitArgs(args);
  // Compile first, so that no test shares the machine with the compiler.
  const built = await run(command, [...cargoArgs, '--no-run', ...(shard ? ['--message-format=json-render-diagnostics'] : [])], directory, Boolean(shard));
  result.buildSeconds = Math.round((Date.now() - start) / 1000);
  if (!built.ok) {
    if (shard) process.stdout.write(built.output.split('\n').filter(line => !line.startsWith('{')).join('\n'));
    return Object.assign(result, { status: 'failed', note: 'does not compile: ' + firstErrors(built.output).join('; ') }) && finish();
  }
  const runs = shard ? shardRuns(built.output, cargoArgs, testArgs, directory, shard) : [{ args: [...cargoArgs, '--no-fail-fast'], names: null }];
  result.tests = 0;
  const broken = [];
  for (const { args: own, names } of runs) {
    const { ok, output } = await run(command, [...own, '--', ...(names?.length ? ['--exact', ...names] : testArgs)], directory);
    const tests = parseTests(output);
    result.tests += tests.passed + tests.failed.length;
    if (names?.length && tests.complete && tests.passed + tests.failed.length !== names.length) broken.push('not every selected test ran');
    if (!ok && !tests.complete) broken.push(firstErrors(output).join('; ') || 'a test program stopped without a result');
    result.failed.push(...tests.failed.map(name => ({ name, args: own })));
  }
  if (result.failed.length) result.status = 'failed';
  if (result.failed.length && result.failed.length <= mostRepeated) {
    for (const failure of result.failed) {
      failure.passed = 0;
      failure.runs = repeats;
      for (let count = 0; count < repeats; count++) {
        const { ok, output } = await run(command, [...failure.args, '--', '--exact', failure.name], directory);
        if (ok && parseTests(output).passed === 1) failure.passed += 1;
      }
    }
    if (result.failed.every(failure => failure.passed === repeats)) result.status = 'repeated';
  }
  if (broken.length) Object.assign(result, { status: 'failed', note: [...new Set(broken)].join('; ') });
  for (const failure of result.failed) delete failure.args;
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
    if (index >= group.prepare.length || result.status !== 'passed') results.push(result);
    save();
  }
  return results.some(result => result.status === 'failed') ? 1 : 0;
}

const minutes = seconds => `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
const cell = text => text.replaceAll('|', '\\|').replaceAll('\n', ' ').replaceAll('<', '&lt;');
const words = { passed: 'passed', repeated: 'passed on repeat', failed: '**failed**' };

export function summarize(plan, files, seconds) {
  const rows = plan.groups.flatMap(group => {
    const results = files.find(file => file.id === group.id)?.results ?? [];
    const planned = group.checks.map(label);
    const missing = planned.filter(step => !results.some(result => result.step === step))
      .map(step => ({ step, seconds: 0, status: 'failed', tests: null, failed: [], note: 'did not finish' }));
    return [...results, ...missing].map(result => ({ ...result, group: group.name }));
  });
  const status = rows.length && rows.every(row => row.status !== 'failed')
    ? rows.some(row => row.status === 'repeated') ? 'passed with repeats' : 'passed' : 'failed';
  const failures = row => [...row.failed.map(({ name, passed, runs }) => `\`${name}\`` + (runs ? ` (repeat: ${passed} of ${runs} passed)` : '')), row.note]
    .filter(Boolean).join('<br>');
  const tests = rows.reduce((total, row) => total + (row.tests ?? 0), 0);
  const order = ['failed', 'repeated', 'passed'];
  const table = [...rows].sort((a, b) => order.indexOf(a.status) - order.indexOf(b.status) || b.seconds - a.seconds)
    .map(row => `| ${row.group} | \`${cell(row.step)}\` | ${minutes(row.seconds)} | ${words[row.status]} | ${row.tests ?? ''} | ${cell(failures(row)).replaceAll('&lt;br>', '<br>')} |`);
  const text = [
    `## Test round: ${status}`, '',
    `Commit \`${plan.head}\`, planned from \`${plan.base}\`. ${rows.length} steps, ${tests} tests, ${minutes(seconds)} from start to end, on GitHub's ubuntu-24.04 (x86-64).`, '',
    ...(status === 'passed with repeats' ? ['Tests in the rows "passed on repeat" failed the first time and then passed every repeat. They depend on the load of the machine and need a fix.', ''] : []),
    '| Job | Step | Time | Result | Tests | Failed tests |', '| --- | --- | ---: | --- | ---: | --- |', ...table, '',
  ].join('\n');
  return { status, text };
}

async function plan() {
  const { planChecks } = await import('./check-stack.mjs');
  const git = (...args) => execFileSync('git', args, { encoding: 'utf8' }).trim();
  const head = git('rev-parse', 'HEAD');
  const base = git('merge-base', 'refs/remotes/origin/main', head);
  const groups = groupChecks(planChecks(process.cwd(), base, head).checks.map(portable));
  return { base, head, started: Math.floor(Date.now() / 1000), groups };
}

async function main([mode, ...args]) {
  if (mode === 'plan') {
    const round = await plan();
    for (const group of round.groups) console.log([group.name, ...group.checks.map(check => '  ' + label(check))].join('\n'));
    const matrix = round.groups.map(group => ({
      id: group.id, name: group.name, cache: group.cache, tools: group.tools === true, console: group.console === true, group: JSON.stringify(group),
    }));
    if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `round=${JSON.stringify(round)}\nmatrix=${JSON.stringify(matrix)}\n`);
    return 0;
  }
  if (mode === 'run') return runGroup(JSON.parse(process.env.ROUND_GROUP), args[0]);
  if (mode === 'summary') {
    const round = JSON.parse(process.env.ROUND_PLAN);
    const files = readdirSync(args[0]).filter(name => name.endsWith('.json')).map(name => JSON.parse(readFileSync(join(args[0], name), 'utf8')));
    const { status, text } = summarize(round, files, Math.floor(Date.now() / 1000) - round.started);
    console.log(text);
    if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, text);
    if (status === 'passed with repeats') console.log('::warning title=Passed with repeats::Some tests failed first and passed when repeated. See the summary.');
    return status === 'failed' ? 1 : 0;
  }
  throw new Error('Usage: node tools/ci/round.mjs plan | run <result file> | summary <directory>');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
