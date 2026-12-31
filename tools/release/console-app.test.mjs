import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { buildNumber, checkOnBranch, consoleVersion, infoPlist } from './console-app.mjs';

const BUILD = { version: '1.2.3', build: 45, commit: 'a'.repeat(40) };
const temporary = (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-console-app-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
};

test('the Console version is a plain version of its own', () => {
  assert.match(consoleVersion(), /^\d+\.\d+\.\d+$/);
  assert.equal(
    consoleVersion(
      '[workspace]\n\n[package]\nname = "x"\nversion = "2.0.1"\n\n[dependencies]\ny = "1"\n',
    ),
    '2.0.1',
  );
  assert.throws(
    () => consoleVersion('[package]\nname = "x"\n\n[dependencies.y]\nversion = "1.0.0"\n'),
    /declares no version/,
  );
  assert.throws(() => consoleVersion('[package]\nversion = "2.0.1-rc.1"\n'), /is not X\.Y\.Z/);
});

test('the build number counts the commits of main', (t) => {
  const root = temporary(t);
  const git = (...args) =>
    execFileSync(
      'git',
      [
        '-c',
        'user.name=Test',
        '-c',
        'user.email=test@example.com',
        '-c',
        'commit.gpgsign=false',
        '-c',
        'core.hooksPath=/dev/null',
        ...args,
      ],
      { cwd: root, encoding: 'utf8', stdio: 'pipe' },
    ).trim();
  git('init', '--quiet', '--initial-branch=main');
  for (const message of ['one', 'two']) {
    git('commit', '--quiet', '--allow-empty', '-m', message);
  }
  assert.equal(buildNumber('HEAD', root), 2);
  // What a branch held before it was merged does not count.
  git('switch', '--quiet', '-c', 'branch');
  for (const message of ['a', 'b', 'c']) {
    git('commit', '--quiet', '--allow-empty', '-m', message);
  }
  git('switch', '--quiet', 'main');
  git('merge', '--quiet', '--no-ff', '-m', 'three', 'branch');
  assert.equal(buildNumber('HEAD', root), 3);
  assert.doesNotThrow(() => checkOnBranch(git('rev-parse', 'main'), 'main', root));
  assert.throws(
    () => checkOnBranch(git('rev-parse', 'branch'), 'main', root),
    /build number is not its own/,
  );

  const shallow = join(root, 'shallow');
  git('clone', '--quiet', '--depth', '1', `file://${root}`, shallow);
  assert.throws(() => buildNumber('HEAD', shallow), /checkout is shallow/);
});

test('Info.plist escapes what it is given', () => {
  assert.match(infoPlist({ ...BUILD, version: '<1&2>' }), /<string>&lt;1&amp;2&gt;<\/string>/);
});
