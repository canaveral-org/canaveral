import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { isAlias, parse, parseDocument, visit } from 'yaml';

import { triggerNames, validationTests } from './check-coverage.mjs';

const directory = new URL('../../.github/workflows/', import.meta.url);
const cargoCache = './.github/actions/cargo-cache';
const cacheCommit = '0057852bfaa89a56745cba8c7296529d2fc39830';
const expression = (source) => `\${{ ${source} }}`;
// https://docs.github.com/en/actions/reference/workflows-and-actions/reusing-workflow-configurations
const callKeys = new Set([
  'name',
  'uses',
  'with',
  'secrets',
  'strategy',
  'needs',
  'if',
  'concurrency',
  'permissions',
  'cache-mode',
]);

function startupErrors(workflows) {
  const issues = [];
  for (const [file, workflow] of Object.entries(workflows)) {
    for (const [id, job] of Object.entries(workflow.jobs ?? {})) {
      const label = `${file} job ${id}`;
      for (const { uses } of job.steps ?? []) {
        // The repository requires a full commit pin for repository actions.
        // A new local action needs its execution policy checked here.
        if (uses?.startsWith('./') && uses !== cargoCache) {
          issues.push(`${label} uses an unchecked local action ${uses}`);
        }
        // Local actions and Docker images use different reference formats.
        if (
          uses &&
          !uses.startsWith('./') &&
          !uses.startsWith('docker://') &&
          !/@[\da-f]{40}$/i.test(uses)
        ) {
          issues.push(`${label} must pin ${uses} to a full commit SHA`);
        }
      }
      if (!job.uses) {
        continue;
      }
      for (const key of Object.keys(job).filter((key) => !callKeys.has(key))) {
        issues.push(`${label} cannot use ${key} when calling a workflow`);
      }
      const target = /^\.\/\.github\/workflows\/([\w.-]+\.ya?ml)$/.exec(job.uses)?.[1];
      if (!target) {
        continue;
      }
      const events = workflows[target]?.on ?? {};
      if (!Object.hasOwn(events, 'workflow_call')) {
        issues.push(`${label} must call an existing workflow_call target`);
        continue;
      }
      const inputs = events.workflow_call?.inputs ?? {};
      const values = job.with ?? {};
      for (const [name, value] of Object.entries(values)) {
        if (!Object.hasOwn(inputs, name)) {
          issues.push(`${label} passes unknown input ${name}`);
        } else if (
          !(typeof value === 'string' && value.includes('${{')) &&
          typeof value !== inputs[name].type
        ) {
          issues.push(`${label} passes the wrong type for ${name}`);
        }
      }
      for (const [name, definition] of Object.entries(inputs)) {
        if (definition.required && !Object.hasOwn(values, name)) {
          issues.push(`${label} omits required input ${name}`);
        }
      }
    }
  }
  return issues;
}

test('repository workflows use full action pins and valid reusable calls', () => {
  const files = readdirSync(directory).filter((file) => /\.ya?ml$/.test(file));
  const workflows = Object.fromEntries(
    files.map((file) => [file, parse(readFileSync(new URL(file, directory), 'utf8'))]),
  );
  assert.deepEqual(startupErrors(workflows), []);
});

// The one reference that follows a branch on purpose: the organisation's
// reusable pull request message workflow, which its policy keeps on @main.
const branchReference = 'seventwo-studio/.github/.github/workflows/pr-message.yml@main';

// Raw-text check: the YAML parser drops comments, so a pin's version comment
// is only visible here. Every pin is "owner/repo[/path]@<40 hex> # vX.Y.Z" and
// every pin of one action (all of its paths) uses one commit and one version.
export function pinCommentErrors(files) {
  const issues = [];
  const seen = new Map();
  for (const [file, text] of Object.entries(files)) {
    for (const [index, line] of text.split('\n').entries()) {
      const match = /^\s*(?:-\s+)?uses:\s*(\S+?)(?:\s+#\s*(.*?))?\s*$/.exec(line);
      if (!match || match[1].startsWith('./') || match[1].startsWith('docker://')) {
        continue;
      }
      const [, reference, comment] = match;
      const label = `${file}:${index + 1} ${reference}`;
      if (reference === branchReference) {
        continue;
      }
      const pin = /^([\w.-]+\/[\w.-]+)(?:\/[\w./-]+)?@([\da-f]{40})$/i.exec(reference);
      if (!pin) {
        continue;
      } // startupErrors reports a reference that is not a full SHA
      if (!/^v\d+\.\d+\.\d+$/.test(comment ?? '')) {
        issues.push(`${label} must end with a version comment such as # v1.2.3`);
        continue;
      }
      const [, action, commit] = pin;
      const known = seen.get(action);
      if (!known) {
        seen.set(action, { commit, version: comment, label });
      } else if (known.commit !== commit || known.version !== comment) {
        issues.push(`${label} disagrees with ${known.label} on the commit or version of ${action}`);
      }
    }
  }
  return issues;
}

function pinFiles() {
  const root = new URL('../../.github/', import.meta.url);
  const files = {};
  for (const file of readdirSync(new URL('workflows/', root)).filter((file) =>
    /\.ya?ml$/.test(file),
  )) {
    files[`workflows/${file}`] = readFileSync(new URL(`workflows/${file}`, root), 'utf8');
  }
  for (const entry of readdirSync(new URL('actions/', root), { withFileTypes: true }).filter(
    (entry) => entry.isDirectory(),
  )) {
    for (const name of ['action.yaml', 'action.yml']) {
      const path = `actions/${entry.name}/${name}`;
      try {
        files[path] = readFileSync(new URL(path, root), 'utf8');
      } catch {
        /* not this extension */
      }
    }
  }
  return files;
}

test('every action pin carries one version comment, and one commit per action', () => {
  const files = pinFiles();
  assert.ok(Object.keys(files).length > 5);
  assert.deepEqual(pinCommentErrors(files), []);
  const cache = Object.values(files)
    .join('\n')
    .match(/actions\/cache\/(?:restore|save)@[\da-f]{40}/g);
  assert.ok(cache.length > 0 && cache.every((use) => use.endsWith(cacheCommit)));
});

test('the only branch reference is the organisation pull request message workflow', () => {
  const sha = 'a'.repeat(40);
  assert.deepEqual(pinCommentErrors({ 'a.yaml': `    uses: ${branchReference}\n` }), []);
  assert.deepEqual(
    pinCommentErrors({ 'a.yaml': `      - uses: actions/checkout@${sha} # v4.4.0\n` }),
    [],
  );
  // Any other branch reference is rejected by startupErrors, not here.
  const startup = startupErrors({
    'a.yaml': { jobs: { j: { steps: [{ uses: 'other/repo@main' }] } } },
  });
  assert.equal(startup.length, 1);
});

test('a pin without a version comment, with a non-semver comment or with two versions fails', () => {
  const a = 'a'.repeat(40);
  const b = 'b'.repeat(40);
  assert.equal(pinCommentErrors({ 'a.yaml': `      - uses: actions/checkout@${a}\n` }).length, 1);
  assert.equal(
    pinCommentErrors({ 'a.yaml': `      - uses: actions/checkout@${a} # main\n` }).length,
    1,
  );
  assert.equal(
    pinCommentErrors({ 'a.yaml': `      - uses: actions/checkout@${a} # v4\n` }).length,
    1,
  );
  const two = pinCommentErrors({
    'a.yaml': `      - uses: actions/cache/save@${a} # v4.3.0\n`,
    'b.yaml': `      - uses: actions/cache/restore@${b} # v4.2.0\n`,
  });
  assert.equal(two.length, 1);
  assert.deepEqual(
    pinCommentErrors({
      'a.yaml': `      - uses: actions/cache/save@${a} # v4.3.0\n`,
      'b.yaml': `      - uses: actions/cache/restore@${a} # v4.3.0\n`,
    }),
    [],
  );
});

function cargoCacheAction() {
  const file = new URL('../actions/cargo-cache/action.yaml', directory);
  const document = parseDocument(readFileSync(file, 'utf8'));
  assert.deepEqual(document.errors, []);
  visit(document, (_key, node) => {
    assert.ok(
      !isAlias(node) && !node.anchor,
      'The runner cannot load anchors or aliases in action metadata',
    );
  });
  return document.toJS();
}

function assertCargoCachePolicy(action) {
  const { steps, ...runtime } = action.runs;
  assert.deepEqual(runtime, { using: 'composite' });
  const caches = [
    {
      id: 'downloads',
      input: 'download-key',
      path: '~/.cargo/registry/cache\n~/.cargo/git/db\n',
      env: {
        CACHE_PREFIX: `cargo-downloads-v2-${expression('runner.os')}-${expression('runner.arch')}-`,
      },
      prefix: expression('env.CACHE_PREFIX'),
      restore: expression('env.CACHE_PREFIX'),
    },
    {
      id: 'build',
      input: 'build-key',
      path: [
        'target/debug/.fingerprint',
        'target/debug/build',
        ...['rlib', 'rmeta', 'dylib', 'so', 'dll', 'd'].map((ext) => `target/debug/deps/*.${ext}`),
        '',
      ].join('\n'),
      env: {
        CACHE_BASE: [
          'cargo-build-v1',
          expression('inputs.platform'),
          expression('runner.arch'),
          expression('inputs.build'),
          'dev-test',
          expression("env.CARGO_PROFILE_DEV_DEBUG || 'default'"),
          expression("env.CARGO_PROFILE_TEST_DEBUG || 'default'"),
          '',
        ].join('-'),
        CACHE_MANIFESTS: `${expression(
          "hashFiles('rust-toolchain.toml', 'Cargo.toml', 'src/core/**/Cargo.toml', 'src/apps/daemon/**/Cargo.toml', 'src/apps/cli/Cargo.toml', 'src/sdk/**/Cargo.toml', 'tools/build/**/Cargo.toml', '.cargo/config', '.cargo/config.toml')",
        )}-`,
      },
      prefix: expression('env.CACHE_BASE') + expression('env.CACHE_MANIFESTS'),
      // Only checks fall back to a cache of other manifests. A run on main saves
      // what it restored, so it starts from matching manifests or from nothing.
      restore: `${expression('env.CACHE_BASE') + expression('env.CACHE_MANIFESTS')}\n${expression(
        "github.ref != 'refs/heads/main' && env.CACHE_BASE || ''",
      )}\n`,
    },
  ];
  assert.deepEqual(
    steps.map(({ name: _name, ...step }) => step),
    [
      ...caches.map(({ id, path, env, prefix, restore }) => ({
        id,
        if: `inputs.mode == 'restore'${id === 'build' ? " && inputs.build != ''" : ''}`,
        uses: `actions/cache/restore@${cacheCommit}`,
        env,
        with: {
          path,
          key: prefix + expression("hashFiles('Cargo.lock')"),
          'restore-keys': restore,
        },
      })),
      ...caches.map(({ input, path }) => ({
        if: `inputs.mode == 'save' && github.ref == 'refs/heads/main' && inputs.${input} != ''`,
        uses: `actions/cache/save@${cacheCommit}`,
        with: { path, key: expression(`inputs.${input}`) },
      })),
    ],
    'Only the four pinned cache steps with their approved paths, keys and main-only writes may run',
  );
  assert.deepEqual(Object.keys(action.outputs).toSorted(), ['build-key', 'download-key']);
  for (const { id, input } of caches) {
    const output = { ...action.outputs[input] };
    delete output.description;
    assert.deepEqual(output, {
      value: expression(
        `steps.${id}.outputs.cache-hit != 'true' && steps.${id}.outputs.cache-primary-key || ''`,
      ),
    });
  }
}

test('the local Cargo cache action follows the required workflow policy', () => {
  assertCargoCachePolicy(cargoCacheAction());
});

for (const [name, mutate] of [
  ['an unpinned action', (action) => action.runs.steps.push({ uses: 'someone/action@main' })],
  [
    'a shell step',
    (action) =>
      action.runs.steps.push({ run: 'echo CACHE_PROBE=1 >> "$GITHUB_ENV"', shell: 'bash' }),
  ],
  [
    'broader build outputs',
    (action) => {
      for (const index of [1, 3]) {
        action.runs.steps[index].with.path = 'target/debug/deps\n';
      }
    },
  ],
  [
    'a key without debuginfo',
    (action) => {
      action.runs.steps[1].env.CACHE_BASE = action.runs.steps[1].env.CACHE_BASE.replaceAll(
        /-\$\{\{ env\.CARGO_PROFILE_(DEV|TEST)_DEBUG.*? \}\}/g,
        '',
      );
    },
  ],
  [
    'a fallback to other manifests on main',
    (action) => {
      action.runs.steps[1].with['restore-keys'] = expression('env.CACHE_BASE');
    },
  ],
  [
    'a non-main save',
    (action) => {
      action.runs.steps[2].if = "inputs.mode == 'save'";
    },
  ],
  [
    'an extra output',
    (action) => {
      action.outputs.extra = { value: 'extra' };
    },
  ],
]) {
  test(`the Cargo cache policy rejects ${name}`, () => {
    const action = cargoCacheAction();
    mutate(action);
    assert.throws(() => assertCargoCachePolicy(action));
  });
}

test('required workflows reject an unchecked local action', () => {
  const workflow = { jobs: { validate: { steps: [{ uses: './.github/actions/unchecked' }] } } };
  assert.deepEqual(startupErrors({ 'validate.yaml': workflow }), [
    'validate.yaml job validate uses an unchecked local action ./.github/actions/unchecked',
  ]);
});

test('one core job fetches the complete lockfile before saving a main download miss', () => {
  const { jobs } = parse(readFileSync(new URL('core.yaml', directory), 'utf8'));
  const writers = Object.keys(jobs).filter((id) =>
    jobs[id].steps.some((step) => step.uses === cargoCache && step.with?.['download-key']),
  );
  assert.deepEqual(writers, ['vm-driver']);
  const { steps } = jobs['vm-driver'];
  const writer = steps.findIndex((step) => step.uses === cargoCache && step.with?.['download-key']);
  assert.ok(writer > 0);
  const fetch = { ...steps[writer - 1] };
  delete fetch.name;
  assert.deepEqual(fetch, {
    if: "github.ref == 'refs/heads/main' && steps.cargo-cache.outputs.download-key != ''",
    run: 'cargo fetch --locked',
  });
  assert.deepEqual(steps[writer].with, {
    mode: 'save',
    'download-key': expression('steps.cargo-cache.outputs.download-key'),
  });
});

// Cargo and npm repeat a download themselves. These programs give up at once.
// Nothing else may run again: a check that fails by chance would end green.
// Cargo installs the pinned toolchain at its first use, without a second try,
// and the Console pins its own.
const consoleFolder = 'src/apps/console';
function toolchains(folder) {
  if (folder === "${{ matrix.console && 'src/apps/console' || '.' }}") {
    return ['.', consoleFolder];
  }
  return [folder.startsWith(consoleFolder) ? consoleFolder : '.'];
}
function singleDownloads(workflows) {
  const once =
    /\b(?:rustup (?:toolchain install|target add)|apt-get (?:update|install)|go install)\b(?!.*\.deb)/;
  // Whole lines, so that no other spelling or a second command gets by.
  const repeated =
    /^(?:(?:\.\.\/)*tools\/ci\/retry\.sh|"\$GITHUB_WORKSPACE\/tools\/ci\/retry\.sh") (?:rustup toolchain install|rustup target add [\w-]+|sudo apt-get update|sudo apt-get install -y --no-install-recommends (?:"\$\{packages\[@\]\}"|[a-z][a-z\d+-]*(?: [a-z][a-z\d+-]*)*)|go install [\w./-]+@v[\d.]+)$/;
  const cargo =
    /^\s*(?:cargo |bash tools\/build\/linux-agent|npm run check:(?!no-python)|node tools\/ci\/round\.mjs run)/m;
  const consoleBuild = /^\s*node tools\/release\/console-(?:app|deb)\.mjs build/m;
  return Object.entries(workflows).flatMap(([file, { jobs }]) =>
    Object.entries(jobs).flatMap(([id, { steps = [], defaults }]) => {
      const issues = steps
        .flatMap(({ run = '' }) => run.replaceAll(/\\\n\s*/g, ' ').split('\n'))
        .map((line) => line.trim())
        .flatMap((line) => {
          if (/\bretry\.sh\b/.test(line)) {
            return repeated.test(line)
              ? []
              : [`${file} job ${id} repeats something else than one download: ${line}`];
          }
          return once.test(line) || (/\bcurl\b/.test(line) && !line.includes('--retry-all-errors'))
            ? [`${file} job ${id} downloads only once: ${line}`]
            : [];
        });
      const installed = new Set();
      const missing = new Set();
      for (const step of steps) {
        const { run = '' } = step;
        const own = toolchains(
          step['working-directory'] ?? defaults?.run?.['working-directory'] ?? '.',
        );
        if (!step.if && /^\S*tools\/ci\/retry\.sh"? rustup toolchain install$/.test(run)) {
          for (const name of own) {
            installed.add(name);
          }
        }
        const built = cargo.test(run) ? own : [];
        const uses = consoleBuild.test(run) ? [consoleFolder] : built;
        if (uses.length > 0 && /^\s*(?:cd|pushd) /m.test(run)) {
          issues.push(`${file} job ${id} changes the folder before Cargo: use working-directory`);
        }
        for (const name of uses.filter((name) => !installed.has(name))) {
          missing.add(name);
        }
      }
      return [
        ...issues,
        ...[...missing].map(
          (name) => `${file} job ${id} starts Cargo in ${name} before it installs the toolchain`,
        ),
      ];
    }),
  );
}

test('a lost connection does not end a required job or a round', () => {
  const files = ['core.yaml', 'validate.yaml', 'round.yaml', 'console-app.yaml'];
  assert.deepEqual(
    singleDownloads(
      Object.fromEntries(
        files.map((file) => [file, parse(readFileSync(new URL(file, directory), 'utf8'))]),
      ),
    ),
    [],
  );
  const issues = (...runs) =>
    singleDownloads({
      'a.yaml': {
        jobs: { one: { steps: runs.map((run) => (typeof run === 'string' ? { run } : run)) } },
      },
    }).length;
  const install = 'tools/ci/retry.sh rustup toolchain install';
  assert.equal(issues(install, 'cargo clippy', 'tools/ci/retry.sh sudo apt-get update'), 0);
  for (const runs of [
    ['cargo clippy'],
    ['cargo clippy', install],
    ['rustup toolchain install'],
    ['sudo apt-get update'],
    ['set -e\n  rustup target add x'],
    ['go install x@v1'],
    ['curl --fail --retry 3 -o a b'],
    [install, 'tools/ci/retry.sh cargo clippy'],
    ["'tools/ci/retry.sh' cargo test"],
    ['tools/ci/retry.sh\tcargo test'],
    ['again=tools/ci/retry.sh'],
    ['tools/ci/retry.sh go install x@v1 && node a.mjs'],
    ['tools/ci/retry.sh sudo apt-get install -y --no-install-recommends ./a.deb'],
    ['tools/ci/retry.sh sudo apt-get install \\\n  ./a.deb'],
    ['tools/ci/retry.sh sudo apt-get install -y --no-install-recommends "$package"'],
    ['sudo apt-get install \\\n  jq'],
    [install, 'cd src/apps/console\ncargo clippy'],
    [{ run: install, if: 'false' }, 'cargo clippy'],
    [install, { run: 'cargo clippy', 'working-directory': consoleFolder }],
    [{ run: install, 'working-directory': consoleFolder }, 'cargo clippy'],
    [install, 'node tools/release/console-app.mjs build --output a'],
  ]) {
    assert.equal(issues(...runs), 1, JSON.stringify(runs));
  }
});

test('a download runs three times before it fails', () => {
  const folder = mkdtempSync(join(tmpdir(), 'retry-'));
  try {
    const script = fileURLToPath(new URL('../../tools/ci/retry.sh', directory));
    for (const [body, status, count] of [
      ['exit 7', 7, 3],
      ['[[ $(wc -l < tries) -ge 2 ]]', 0, 2],
      ['[[ $0 == "one two" ]]', 0, 1],
    ]) {
      const result = spawnSync(
        'bash',
        [script, 'bash', '-c', `echo x >> tries; ${body}`, 'one two'],
        {
          cwd: folder,
          encoding: 'utf8',
          env: { ...process.env, RETRY_PAUSES: '0 0' },
        },
      );
      const tries = readFileSync(join(folder, 'tries'), 'utf8').length / 2;
      assert.deepEqual(
        [result.status, tries, result.stdout.match(/::warning/g)?.length ?? 0],
        [status, count, count - 1],
        body,
      );
      rmSync(join(folder, 'tries'));
    }
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});

test('action pins reject a truncated SHA before GitHub loads the workflow', () => {
  const fullPin = 'actions/setup-node@49933ea5288caeca8642d1e84afbd3f7d6820020';
  const shortPin = fullPin.replace('84afbd', '84bd');
  const step = { uses: shortPin };
  const workflow = { jobs: { detect: { steps: [step] } } };
  const check = () => startupErrors({ 'validate.yaml': workflow });
  assert.deepEqual(check(), [`validate.yaml job detect must pin ${shortPin} to a full commit SHA`]);
  step.uses = fullPin;
  assert.deepEqual(check(), []);
});

test('caller jobs reject step keys, missing inputs and wrong literal types', () => {
  const callee = {
    on: { workflow_call: { inputs: { jobs: { type: 'string', required: true } } } },
  };
  const caller = {
    jobs: { core: { uses: './.github/workflows/core.yaml', steps: [], with: { flag: true } } },
  };
  const check = () => startupErrors({ 'validate.yaml': caller, 'core.yaml': callee });
  assert.deepEqual(check(), [
    'validate.yaml job core cannot use steps when calling a workflow',
    'validate.yaml job core passes unknown input flag',
    'validate.yaml job core omits required input jobs',
  ]);
  delete caller.jobs.core.steps;
  caller.jobs.core.with = { jobs: false };
  assert.deepEqual(check(), ['validate.yaml job core passes the wrong type for jobs']);
});

test('main validation calls the full workflow unless enforce mode has a positive verification', (t) => {
  const load = (file) => parse(readFileSync(new URL(file, directory), 'utf8'));
  const main = load('main.yaml');
  const validate = load('validate.yaml');
  assert.deepEqual(main.on, { push: { branches: ['main'] }, workflow_dispatch: null });
  assert.deepEqual(main.concurrency, {
    group: 'main-${{ github.run_id }}',
    'cancel-in-progress': false,
  });
  assert.equal(Object.hasOwn(validate.on, 'push'), false);
  for (const event of ['workflow_call', 'workflow_dispatch', 'pull_request', 'merge_group']) {
    assert.ok(Object.hasOwn(validate.on, event), event);
  }
  assert.deepEqual(Object.keys(main.jobs), ['verify', 'full', 'refresh-caches']);
  const { verify, full } = main.jobs;
  assert.equal(verify.if, "github.ref == 'refs/heads/main'");
  assert.equal(full.needs, 'verify');
  assert.equal(full.uses, './.github/workflows/validate.yaml');
  assert.equal(
    full.if,
    "${{ always() && github.ref == 'refs/heads/main' && (needs.verify.result != 'success' || needs.verify.outputs.mode != 'enforce' || needs.verify.outputs.verified != 'true') }}",
  );
  const step = verify.steps.find((step) => step.id === 'queue');
  assert.ok(['enforce', 'shadow'].includes(step.env.MAIN_VALIDATION_MODE));
  assert.equal(step.run, 'node tools/ci/ci-gate.mjs --verify-main');
  const dir = mkdtempSync(join(tmpdir(), 'canaveral-main-outputs-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const output = join(dir, 'output');
  execFileSync(process.execPath, step.run.split(' ').slice(1), {
    cwd: new URL('../../', import.meta.url),
    env: { GITHUB_OUTPUT: output, MAIN_VALIDATION_MODE: step.env.MAIN_VALIDATION_MODE },
  });
  const outputs = readFileSync(output, 'utf8')
    .trimEnd()
    .split('\n')
    .map((line) => line.split('=')[0]);
  assert.deepEqual(outputs.toSorted(), Object.keys(verify.outputs).toSorted());
  for (const name of outputs) {
    const source = `steps.${step.id}.outputs.${name}`;
    const expression =
      name === 'reason' ? `${source} || 'The verification job did not report a decision.'` : source;
    assert.equal(verify.outputs[name], `\${{ ${expression} }}`);
  }

  // Evaluate the tested expression with each verifier result and mode. It is
  // restricted to the literal shape above before being evaluated.
  // oxlint-disable-next-line no-new-func -- runs the literal workflow condition checked above
  const shouldRun = new Function('needs', 'github', 'always', `return ${full.if.slice(3, -2)}`);
  for (const mode of ['enforce', 'shadow', '']) {
    for (const result of ['success', 'failure', 'cancelled', 'skipped']) {
      for (const verified of ['true', 'false', '']) {
        const needs = { verify: { result, outputs: { mode, verified } } };
        assert.equal(
          shouldRun(needs, { ref: 'refs/heads/main' }, () => true),
          mode !== 'enforce' || result !== 'success' || verified !== 'true',
          JSON.stringify({ mode, result, verified }),
        );
        assert.equal(
          shouldRun(needs, { ref: 'refs/heads/topic' }, () => true),
          false,
          'a dispatch on another branch runs nothing',
        );
      }
    }
  }
});

test('only a manual dispatch can rebuild shared caches after exact main verification', () => {
  const load = (file) => parse(readFileSync(new URL(file, directory), 'utf8'));
  const { verify, 'refresh-caches': refresh } = load('main.yaml').jobs;
  assert.equal(
    verify.steps.some((step) => step.id === 'caches'),
    false,
  );
  assert.equal(refresh.needs, 'verify');
  assert.equal(refresh.uses, './.github/workflows/core.yaml');
  assert.equal(
    refresh.if,
    "github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main'" +
      " && needs.verify.result == 'success' && needs.verify.outputs.mode == 'enforce' && needs.verify.outputs.verified == 'true'",
  );

  // Test the literal condition above against both workflow entry points.
  // oxlint-disable-next-line no-new-func -- runs the literal workflow condition checked above
  const scheduled = new Function('github', 'needs', `return ${refresh.if}`);
  for (const event_name of ['push', 'workflow_dispatch']) {
    for (const ref of ['refs/heads/main', 'refs/heads/topic']) {
      const manual = event_name === 'workflow_dispatch' && ref === 'refs/heads/main';
      for (const [result, mode, verified] of [
        ['success', 'enforce', 'true'],
        ['success', 'shadow', 'true'],
        ['success', 'enforce', 'false'],
        ['failure', 'enforce', 'true'],
        ['cancelled', 'enforce', 'true'],
        ['skipped', '', ''],
      ]) {
        const needs = { verify: { result, outputs: { mode, verified } } };
        assert.equal(
          scheduled({ event_name, ref }, needs),
          manual && result === 'success' && mode === 'enforce' && verified === 'true',
          JSON.stringify({ event_name, ref, result, mode, verified }),
        );
      }
    }
  }

  const core = load('core.yaml');
  const saves = (job) =>
    job.steps.some(
      ({ uses, with: inputs }) =>
        uses === `actions/cache/save@${cacheCommit}` ||
        (uses === cargoCache && inputs?.mode === 'save'),
    );
  const writers = Object.keys(core.jobs).filter((id) => saves(core.jobs[id]));
  assert.ok(writers.includes('foundation') && writers.includes('console'));
  assert.deepEqual(
    JSON.parse(refresh.with.jobs),
    Object.fromEntries(writers.map((id) => [id, true])),
  );
});

// A called workflow may request only permissions its caller grants; GitHub
// otherwise rejects the whole run at startup, before any job reports.
// https://docs.github.com/en/actions/sharing-automations/reusing-workflows#access-and-permissions
const levels = { none: 0, read: 1, write: 2 };
const scopes = [
  'actions',
  'attestations',
  'checks',
  'contents',
  'deployments',
  'discussions',
  'id-token',
  'issues',
  'models',
  'packages',
  'pages',
  'pull-requests',
  'repository-projects',
  'security-events',
  'statuses',
];

function permissionSet(value, label, issues) {
  if (value === undefined) {
    return;
  }
  if (value === 'read-all' || value === 'write-all') {
    return Object.fromEntries(scopes.map((scope) => [scope, value === 'read-all' ? 1 : 2]));
  }
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    issues.push(`${label} has unsupported permissions ${JSON.stringify(value)}`);
    return {};
  }
  const set = {};
  for (const [scope, level] of Object.entries(value)) {
    if (!Object.hasOwn(levels, level)) {
      issues.push(`${label} has unsupported level ${level} for ${scope}`);
    } else {
      set[scope] = levels[level];
    }
  }
  return set;
}

export function permissionErrors(workflows) {
  const issues = [];
  const name = (level) => Object.keys(levels).find((key) => levels[key] === level);
  function within(requested, granted, label) {
    for (const [scope, level] of Object.entries(requested ?? {})) {
      if (level > (granted[scope] ?? 0)) {
        issues.push(
          `${label} requests ${scope}: ${name(level)} but its caller grants ${name(granted[scope] ?? 0)}`,
        );
      }
    }
  }
  // Checks one call edge and every call the callee makes in turn, with the
  // permissions it can actually hold.
  function visit(target, granted, path) {
    const callee = workflows[target];
    if (!callee || path.includes(target)) {
      return;
    }
    const label = [...path, target].join(' -> ');
    const top = permissionSet(callee.permissions, label, issues);
    within(top, granted, label);
    for (const [id, job] of Object.entries(callee.jobs ?? {})) {
      const own = permissionSet(job.permissions, `${label} job ${id}`, issues);
      within(own, granted, `${label} job ${id}`);
      const nested = /^\.\/\.github\/workflows\/([\w.-]+\.ya?ml)$/.exec(job.uses ?? '')?.[1];
      if (nested) {
        visit(nested, own ?? top ?? granted, [...path, target]);
      }
    }
  }
  for (const [file, workflow] of Object.entries(workflows)) {
    if (
      Object.hasOwn(workflow.on ?? {}, 'workflow_call') &&
      Object.keys(workflow.on).length === 1
    ) {
      continue;
    }
    const top = permissionSet(workflow.permissions, file, issues);
    for (const [id, job] of Object.entries(workflow.jobs ?? {})) {
      const target = /^\.\/\.github\/workflows\/([\w.-]+\.ya?ml)$/.exec(job.uses ?? '')?.[1];
      if (!target) {
        continue;
      }
      const granted = permissionSet(job.permissions, `${file} job ${id}`, issues) ?? top;
      // The default token permissions are a repository setting this check cannot read.
      if (!granted) {
        issues.push(`${file} job ${id} must declare the permissions it grants ${target}`);
        continue;
      }
      visit(target, granted, [`${file} job ${id}`]);
    }
  }
  return issues;
}

test('every caller grants each permission its called workflows request', () => {
  const files = readdirSync(directory).filter((file) => /\.ya?ml$/.test(file));
  const workflows = Object.fromEntries(
    files.map((file) => [file, parse(readFileSync(new URL(file, directory), 'utf8'))]),
  );
  assert.deepEqual(permissionErrors(workflows), []);
  // The dispatched soak and the main fallback call the full validation workflow.
  const callers = Object.entries(workflows).flatMap(([file, workflow]) =>
    Object.entries(workflow.jobs ?? {})
      .filter(([, job]) => job.uses === './.github/workflows/validate.yaml')
      .map(([id]) => `${file}/${id}`),
  );
  assert.deepEqual(callers.toSorted(), ['main.yaml/full']);
});

test('the permission check rejects a callee that exceeds any caller, at any depth', () => {
  const caller = {
    on: { workflow_dispatch: null },
    permissions: { contents: 'write' },
    jobs: {
      call: {
        uses: './.github/workflows/middle.yaml',
        permissions: { contents: 'read', actions: 'read' },
      },
    },
  };
  const middle = {
    on: { workflow_call: {} },
    permissions: { contents: 'read' },
    jobs: {
      detect: { permissions: { actions: 'read' } },
      inner: { uses: './.github/workflows/leaf.yaml' },
    },
  };
  const leaf = {
    on: { workflow_call: {} },
    jobs: { gate: { permissions: { contents: 'read', 'pull-requests': 'read' } } },
  };
  const check = () =>
    permissionErrors({ 'caller.yaml': caller, 'middle.yaml': middle, 'leaf.yaml': leaf });
  assert.deepEqual(check(), [
    'caller.yaml job call -> middle.yaml -> leaf.yaml job gate requests pull-requests: read but its caller grants none',
  ]);
  leaf.jobs.gate.permissions['pull-requests'] = 'none';
  assert.deepEqual(check(), []);
  // The inner call inherits the middle workflow's own set, not the outer grant.
  leaf.jobs.gate.permissions.actions = 'read';
  assert.deepEqual(check(), [
    'caller.yaml job call -> middle.yaml -> leaf.yaml job gate requests actions: read but its caller grants none',
  ]);
  delete leaf.jobs.gate.permissions.actions;
  middle.permissions = 'write-all';
  assert.match(
    check().join('\n'),
    /middle\.yaml requests actions: write but its caller grants read/,
  );
  middle.permissions = { contents: 'read' };
  delete caller.jobs.call.permissions;
  caller.permissions = undefined;
  assert.deepEqual(check(), [
    'caller.yaml job call must declare the permissions it grants middle.yaml',
  ]);
});

test('a change to a boundary input always runs boundary enforcement', () => {
  const validate = parse(readFileSync(new URL('validate.yaml', directory), 'utf8')).jobs.validate;
  assert.ok(validationTests.split(' ').includes('tools/ci/check-boundaries.test.mjs'));
  for (const run of [
    'npm run check:boundaries',
    'node tools/ci/dependency-graph.mjs --check',
    'npm run check:no-python',
    'node tools/ci/check-evidence.mjs',
  ]) {
    const steps = validate.steps.filter((step) => step.run === run);
    assert.deepEqual(
      steps.map(({ name: _name, ...step }) => step),
      [{ run }],
    );
  }
  const proof = validate.steps.find((step) => step.id === 'core-coverage');
  assert.equal(proof.if, undefined);
  assert.equal(proof['continue-on-error'], undefined);
  assert.match(
    proof.run,
    /^node tools\/ci\/check-coverage\.mjs --sources\necho 'inventory=sources' >> "\$GITHUB_OUTPUT"\necho 'checked=true' >> "\$GITHUB_OUTPUT"\n?$/,
  );
  // The job follows the event alone: no plan output, no detector and no area
  // decide whether it runs.
  assert.doesNotMatch(validate.if ?? '', /needs\.|plan|fromJSON/);
  assert.equal(validate.needs, undefined);
  const areas = JSON.parse(readFileSync(new URL('./ci-areas.json', import.meta.url), 'utf8'));
  assert.equal(areas.jobs.validate, undefined);
  assert.ok(areas.paths.tooling.includes('tools/ci/boundaries.json'));
});

test('hosted validation, image builds and dispatches never execute development suites', () => {
  const { jobs } = parse(readFileSync(new URL('core.yaml', directory), 'utf8'));
  for (const [id, run] of [
    ['foundation', 'npm run check:generated'],
    ['foundation-store', 'cargo deny --locked check advisories licenses sources bans'],
    ['console', 'cargo deny --locked check'],
    ['console-link', 'cargo build --locked'],
    ['console-daemon', 'cargo build --locked -p canaverald --bin canaverald'],
    [
      'installer-windows',
      'cargo check -p canaverald --bin canaverald --test install_commands --locked',
    ],
    [
      'installer-windows',
      'cargo check -p canaverald --bin canaverald --test install_commands --no-default-features --locked',
    ],
    ['tools', 'node tools/release/goldens.mjs check --against-tag v0.10.0-rc.1'],
  ]) {
    assert.ok(
      jobs[id].steps.some((step) => step.run === run && !step.if && !step['continue-on-error']),
      id,
    );
  }
  const suites =
    /\b(?:cargo (?:test|nextest)|swift test|node --test|npm (?:run )?test|npm run check:stack|repeat-tests\.sh|check\.sh (?:proofs|joint-|loss-|projection|mutations|witnesses|soak)|image-trial\/|host-executor-(?:vm-)?fixture|check-protected-vm-lifecycle|check-supervisor-systemd|test-(?:linux|macos)\.sh)/;
  // Canaveral OS is only proven by building and booting it. A pull request that
  // changes it does so on hosted machines, and that is the os-ci check.
  const osSuites = new Set([
    'Test the release tracks, and who can sign for them',
    'Check the format, the lint and the tests',
  ]);
  for (const file of readdirSync(directory).filter((name) => /\.ya?ml$/.test(name))) {
    const workflow = parse(readFileSync(new URL(file, directory), 'utf8'));
    for (const [id, job] of Object.entries(workflow.jobs)) {
      for (const step of job.steps ?? []) {
        const command = step.run ?? '';
        if (!(file === 'os.yaml' && osSuites.has(step.name))) {
          assert.doesNotMatch(command, suites, `${file}/${id}`);
        }
        for (const line of command
          .split('\n')
          .filter((line) => line.includes('check-coverage.mjs'))) {
          assert.equal(line.trim(), 'node tools/ci/check-coverage.mjs --sources', `${file}/${id}`);
        }
      }
    }
  }
});

test('release workflows keep write access in the publish job', () => {
  const read = (name) => parse(readFileSync(new URL(name, directory), 'utf8'));
  const release = read('release.yaml');
  const candidate = read('release-candidate.yaml');
  const writes = [];
  const idTokens = [];
  for (const [file, workflow] of [
    ['release.yaml', release],
    ['release-candidate.yaml', candidate],
  ]) {
    assert.deepEqual(workflow.permissions, {}, `${file} grants top-level permissions`);
    for (const [name, job] of Object.entries(workflow.jobs)) {
      const permissions = job.permissions ?? {};
      if (typeof permissions !== 'object') {
        assert.fail(`${file} job ${name} grants ${permissions}`);
      }
      for (const [scope, level] of Object.entries(permissions)) {
        if (level !== 'write') {
          continue;
        }
        if (scope === 'id-token') {
          idTokens.push(`${file}:${name}`);
        } else if (!(
          file === 'release-candidate.yaml' &&
          name === 'attest' &&
          scope === 'attestations'
        )) {
          writes.push(`${file}:${name}:${scope}`);
        }
      }
    }
  }
  assert.deepEqual(writes, ['release.yaml:publish:contents']);
  assert.deepEqual(idTokens.toSorted(), ['release-candidate.yaml:attest', 'release.yaml:sign']);
  const { publish, postcheck } = release.jobs;
  assert.deepEqual(publish.permissions, { contents: 'write' });
  assert.equal(publish.if, "github.event_name == 'push'");
  assert.equal(publish.environment, undefined);
  assert.deepEqual(release.on.push, { tags: ['v*'] });
  assert.deepEqual(postcheck.permissions, {});
  assert.equal(release.concurrency['cancel-in-progress'], false);
});

// A pull request runs its own copy of a workflow, so a key in one would be a key for anyone.
test('nothing that a pull request starts can reach a signing key', () => {
  const allowed = new Set(['push', 'workflow_dispatch']);
  const guarded = [];
  for (const file of readdirSync(directory).filter((file) => /\.ya?ml$/.test(file))) {
    const text = readFileSync(new URL(file, directory), 'utf8');
    const workflow = parse(text);
    const jobs = Object.entries(workflow.jobs).filter(([, job]) => job.environment !== undefined);
    const secrets = [...text.matchAll(/secrets(?:\.|\[)\s*['"]?(\w+)/g)]
      .map((match) => match[1])
      .filter((name) => name !== 'GITHUB_TOKEN');
    if (jobs.length === 0 && secrets.length === 0) {
      continue;
    }
    guarded.push(file);
    for (const event of triggerNames(workflow.on)) {
      // GitHub starts a schedule only from the default branch.
      if (file === 'os-nightly-build.yaml' && event === 'schedule') {
        continue;
      }
      assert.ok(allowed.has(event), `${file} holds keys and starts on ${event}`);
    }
    // Outside its environment a job has no key to read.
    for (const [name, job] of Object.entries(workflow.jobs)) {
      if (JSON.stringify(job).includes('secrets')) {
        assert.ok(job.environment, `${file} job ${name} reads a secret outside an environment`);
      }
    }
  }
  assert.deepEqual(guarded.toSorted(), [
    'console-release.yaml',
    'os-dev-build.yaml',
    'os-nightly-build.yaml',
    'os-stable-build.yaml',
    'release-candidate.yaml',
  ]);
});

test('the OS publishes nothing until the owner has turned that on', () => {
  for (const track of ['dev', 'nightly', 'stable']) {
    const { permissions, jobs } = parse(
      readFileSync(new URL(`os-${track}-build.yaml`, directory), 'utf8'),
    );
    assert.deepEqual(permissions, {});
    assert.equal(
      jobs.plan.if,
      "github.repository_id == '1445961009' && vars.CANAVERAL_OS_PUBLISHING == 'enabled' && github.ref == 'refs/heads/main'",
    );
    // Every other job needs the plan, which also refuses unprotected keys.
    for (const [name, job] of Object.entries(jobs)) {
      if (name !== 'plan') {
        assert.ok([job.needs].flat().includes('plan'), `${track} ${name}`);
      }
    }
  }
});

test('the console release stays off, builds without keys and publishes without them', () => {
  const {
    on: events,
    permissions,
    concurrency,
    jobs,
  } = parse(readFileSync(new URL('console-release.yaml', directory), 'utf8'));
  assert.deepEqual(events.push.branches, ['main']);
  assert.deepEqual(permissions, {});
  assert.equal(concurrency['cancel-in-progress'], false);
  assert.equal(
    jobs.guard.if,
    "vars.CANAVERAL_CONSOLE_SIGNING == 'enabled' && github.ref == 'refs/heads/main'",
  );
  // Every other job needs the guard, or a job that needs it.
  const needs = (name) => [jobs[name].needs ?? []].flat();
  const guarded = (name) =>
    name === 'guard' || (needs(name).length > 0 && needs(name).every(guarded));
  assert.deepEqual(
    Object.keys(jobs).filter((name) => !guarded(name)),
    [],
  );
  const writes = Object.entries(jobs)
    .filter(([, job]) => Object.values(job.permissions).includes('write'))
    .map(([name]) => name);
  assert.deepEqual(writes, ['publish']);
  for (const name of ['guard', 'build', 'check', 'check-promoted', 'publish']) {
    assert.equal(jobs[name].environment, undefined, name);
    assert.doesNotMatch(JSON.stringify(jobs[name]), /secrets/, name);
  }
  // What an app starts can outlive its step and read the key of a later one, so
  // the app runs only where there is none, and nothing is published before that.
  for (const [name, job] of Object.entries(jobs)) {
    const commands = job.steps.flatMap((step) => (step.run ?? '').split('\n'));
    const runs = commands.filter(
      (line) =>
        /console-app\.mjs (?:build|check)|Contents\/MacOS|\bopen\b/.test(line) &&
        !line.includes('--without-running'),
    );
    assert.deepEqual(job.environment ? runs : [], [], `${name} has a key and runs the app`);
    if (name.startsWith('check')) {
      assert.equal(runs.length, 1);
    }
  }
  // Each build is published after its own check only, so an old build that fails
  // cannot hold up a new one.
  const downloads = (name) =>
    jobs[name].steps
      .filter((step) => step.uses?.startsWith('actions/download-artifact@'))
      .map((step) => [step.with.name, step.if]);
  assert.deepEqual(
    [needs('check'), downloads('check')],
    [['sign'], [['console-update-dev', undefined]]],
  );
  assert.deepEqual(
    [needs('check-promoted'), downloads('check-promoted')],
    [['promote'], [['console-update-promoted', undefined]]],
  );
  assert.deepEqual(downloads('publish'), [
    ['console-update-dev', "needs.check.result == 'success'"],
    ['console-update-promoted', "needs.check-promoted.result == 'success'"],
  ]);
  assert.equal(
    jobs.publish.if,
    "${{ !cancelled() && (needs.check.result == 'success' || needs.check-promoted.result == 'success') }}",
  );
  assert.ok(['check', 'check-promoted'].every((name) => needs('publish').includes(name)));
  // The bundle of an older commit is checked by the script of that commit.
  assert.equal(jobs['check-promoted'].steps[0].with.ref, '${{ needs.promote.outputs.commit }}');
  // A stable build waits for the reviewer of release-signing.
  assert.equal(
    jobs.promote.environment,
    "${{ inputs.track == 'stable' && 'release-signing' || 'console-signing' }}",
  );
  assert.equal(jobs.sign.environment, 'console-signing');
  assert.doesNotMatch(JSON.stringify(jobs.sign), /STABLE_UPDATE_KEY/);
});
