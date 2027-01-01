// Who can reach the keys and the tracks. These tests read the workflows; the
// two environments on GitHub, limited to main, are what enforces it.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const folder = new URL('../../../../.github/workflows/', import.meta.url);
const workflows = new Map(
  readdirSync(folder)
    .filter((name) => /^os[.-]/.test(name))
    .map((name) => [
      name,
      readFileSync(new URL(name, folder), 'utf8').replaceAll(/^\s*#.*\n/gm, ''),
    ]),
);
const section = (text, name) =>
  new RegExp(`^${name}:(.*\\n(?:[ ].*\\n|\\n)*)`, 'm').exec(text)?.[1] ?? '';
const triggers = (text) =>
  [...section(text, 'on').matchAll(/^ {2}([a-z_]+):/gm)].map((match) => match[1]).toSorted();
const jobs = (text) =>
  new Map(
    section(text, 'jobs')
      .split(/^(?= {2}[a-z-]+:\n)/m)
      .filter((job) => /^ {2}[a-z-]+:\n/.test(job))
      .map((job) => [/^ {2}([a-z-]+):/.exec(job)[1], job]),
  );
const publishing = ['os-dev-build.yaml', 'os-nightly-build.yaml', 'os-stable-build.yaml'];

test('a pull request, from a fork or not, starts no job with a key or with rights', () => {
  assert.deepEqual(triggers(workflows.get('os-dev-build.yaml')), ['push', 'workflow_dispatch']);
  assert.match(
    section(workflows.get('os-dev-build.yaml'), 'on'),
    /push:\n {4}branches: \[main\]\n/,
  );
  assert.deepEqual(triggers(workflows.get('os-nightly-build.yaml')), [
    'schedule',
    'workflow_dispatch',
  ]);
  assert.deepEqual(triggers(workflows.get('os-stable-build.yaml')), ['workflow_dispatch']);
  for (const [name, text] of workflows) {
    // These two give the code of a pull request the rights of this repository.
    assert.doesNotMatch(section(text, 'on'), /pull_request_target|workflow_run/, name);
    if (publishing.includes(name)) {
      continue;
    }
    assert.doesNotMatch(text, /\bsecrets\b|environment:|: write\b|write-all/, name);
    assert.match(text, /^permissions:\n {2}contents: read\n(?! )/m, name);
  }
});

test('a dev build waits for the last one, and none is dropped while it waits', () => {
  assert.match(
    workflows.get('os-dev-build.yaml'),
    /^concurrency:\n {2}group: os-dev-build\n {2}queue: max\n/m,
  );
  assert.match(
    readFileSync(new URL('plan.mjs', import.meta.url), 'utf8'),
    /newest !== env\.GITHUB_SHA/,
  );
});

test('every key comes from a protected environment, and only main gets that far', () => {
  for (const name of publishing) {
    const text = workflows.get(name);
    assert.match(text, /^permissions: \{\}\n/m, name);
    const all = jobs(text);
    assert.match(
      all.get('plan'),
      /\n {4}if: github\.repository_id == '1445961009' && vars\.CANAVERAL_OS_PUBLISHING == 'enabled' && github\.ref == 'refs\/heads\/main'\n/,
      name,
    );
    assert.match(all.get('plan'), /node tools\/release\/plan\.mjs/, name);
    for (const [job, body] of all) {
      if (job !== 'plan') {
        assert.match(body, /\n {4}needs: (?:plan|\[plan, [a-z, ]+\])\n/, `${name} ${job}`);
      }
      const keyed = /secrets\./.test(body);
      const environment = /\n {4}environment: (\S+)\n/.exec(body)?.[1];
      assert.equal(
        environment,
        keyed ? ({ 'os-stable-build.yaml': 'os-stable' }[name] ?? 'os-dev') : undefined,
        `${name} ${job}`,
      );
      if (/: write\n/.test(body)) {
        assert.ok(keyed, `${name} ${job} can write without a key`);
      }
      assert.doesNotMatch(body, /secrets: inherit|secrets\[/, `${name} ${job}`);
    }
  }
});

test('the code of others never runs next to a key', () => {
  const all = jobs(workflows.get('os-dev-build.yaml'));
  assert.match(all.get('programs'), /programs\.sh/);
  assert.doesNotMatch(all.get('programs'), /secrets\./);
  for (const name of publishing) {
    for (const [job, body] of jobs(workflows.get(name))) {
      if (/secrets\./.test(body)) {
        assert.doesNotMatch(body, /\bcargo\b|npm |programs\.sh/, `${name} ${job}`);
      }
    }
  }
  // Only the key for what starts a machine is there while an image is built.
  assert.deepEqual(
    [...all.get('build').matchAll(/secrets\.(\w+)/g)].map((match) => match[1]),
    ['BOOT_KEY'],
  );
  for (const variable of ['DAEMON', 'CONNECTION', 'SETUP']) {
    assert.match(all.get('build'), new RegExp(`CANAVERAL_OS_${variable}=`));
  }
});

test('the daemon of a build serves the Console', () => {
  const all = jobs(workflows.get('os-dev-build.yaml'));
  assert.match(all.get('page'), /console-web\.sh "\$RUNNER_TEMP\/console-web"\n/);
  assert.doesNotMatch(all.get('page'), /secrets\./);
  assert.match(all.get('programs'), /\n {4}needs: \[plan, page\]\n/);
  assert.match(
    all.get('programs'),
    /name: console-web\n {10}path: src\/os\/console-web\n[\s\S]*CANAVERAL_CONSOLE_WEB=\$PWD\/console-web sh tools\/release\/programs\.sh/,
  );
});

test('the job that opens the stable key builds nothing', () => {
  const body = jobs(workflows.get('os-stable-build.yaml')).get('publish');
  const commands = [...body.matchAll(/^ {8}run: (.*)$/gm)].map((match) => match[1]);
  assert.deepEqual(commands, ['sh tools/release/with-key.sh publish stable "$VERSION" candidate']);
});

test('no text from outside becomes a part of a command', () => {
  for (const name of publishing) {
    for (const [, command] of workflows.get(name).matchAll(/^ +run: (\|\n(?: {10}.*\n)+|.*\n)/gm)) {
      assert.doesNotMatch(command.replace('${{ matrix.qemu }}', ''), /\$\{\{/, name);
    }
  }
});

test('every job uses the same container as the image build, and pins each action', () => {
  const image = /image: (debian@sha256:[0-9a-f]{64})\n/.exec(workflows.get('os.yaml'))[1];
  for (const [name, text] of workflows) {
    for (const [, used] of text.matchAll(/^ +image: (\S+)$/gm)) {
      assert.equal(used, image, name);
    }
    for (const [, action] of text.matchAll(/uses: (\S+)/g)) {
      assert.match(action, /^\.\/|@[0-9a-f]{40}$/, name);
    }
  }
});
