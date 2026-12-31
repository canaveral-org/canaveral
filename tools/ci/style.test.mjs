import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  accessSync,
  chmodSync,
  constants,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  format,
  formatterOf,
  lintPolicyProblems,
  main,
  pinnedTool,
  rustWorkspaces,
} from './style.mjs';

const ROOT = fileURLToPath(new URL('../..', import.meta.url));

function repository(t, files) {
  const root = mkdtempSync(join(tmpdir(), 'canaveral-style-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const [path, content] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), content);
  }
  execFileSync('git', ['init', '-q'], { cwd: root });
  execFileSync('git', ['add', '-A'], { cwd: root });
  return root;
}

test('each kind of file has one formatter', () => {
  const owners = {
    'src/lib.rs': 'rustfmt',
    'tools/a.mjs': 'oxfmt',
    'a/b.yaml': 'oxfmt',
    'Cargo.toml': 'oxfmt',
    '.oxlintrc.jsonc': 'oxfmt',
    'a/View.swift': 'swiftformat',
    'a/run.sh': 'shfmt',
    'README.md': undefined,
  };
  for (const [path, formatter] of Object.entries(owners)) {
    assert.equal(formatterOf(path, ''), formatter, path);
  }
  for (const line of ['#!/bin/sh', '#!/usr/bin/env bash', '#!/bin/busybox sh']) {
    assert.equal(formatterOf('tools/lab/lab', `${line}\n`), 'shfmt', line);
  }
  assert.equal(formatterOf('tools/lab/lab', '#!/usr/bin/env node\n'), undefined);
  assert.equal(formatterOf('notes', 'run it with sh\n'), undefined);
});

test('the committed manifests all take the same Rust rules', () => {
  assert.deepEqual(lintPolicyProblems(ROOT), []);
});

test('a crate that leaves the shared Rust rules is reported', (t) => {
  const rules = (prefix, level) =>
    `[${prefix}lints.rust]\nunreachable_pub = "warn"\n\n[${prefix}lints.clippy]\ntodo = "${level}"\n`;
  const root = repository(t, {
    'Cargo.toml': `[workspace]\n\n${rules('workspace.', 'warn')}`,
    'src/good/Cargo.toml': '[package]\n\n[lints]\nworkspace = true\n',
    'src/bad/Cargo.toml': '[package]\n',
    'src/apps/console/Cargo.toml': `[workspace]\n\n${rules('', 'allow')}`,
    'src/os/setup/Cargo.toml': `[workspace]\n\n# A comment is fine.\n${rules('', 'warn')}`,
  });
  assert.deepEqual(lintPolicyProblems(root), [
    'src/apps/console/Cargo.toml: [lints.clippy] must repeat [workspace.lints.clippy]',
    'src/bad/Cargo.toml: add [lints] with workspace = true',
  ]);
});

test('every Cargo workspace is formatted', () => {
  const manifests = execFileSync('git', ['ls-files', '--', ':(glob)**/Cargo.toml'], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  const found = manifests
    .trim()
    .split('\n')
    .filter((path) => /^\[workspace\]$/mu.test(readFileSync(join(ROOT, path), 'utf8')))
    .map(dirname);
  assert.deepEqual(found.toSorted(), rustWorkspaces.toSorted());
});

test(
  'a Rust file that no `mod` names is formatted too',
  { skip: spawnSync('rustfmt', ['--version']).status !== 0 && 'rustfmt is not installed' },
  async (t) => {
    const root = repository(t, {
      'Cargo.toml': '[workspace]\n\n[workspace.package]\nedition = "2021"\n',
      'tests/proof.rs': 'mod part {\n    include!("part.rs");\n}\n',
      'tests/part.rs': 'fn  part( ){}\n',
    });
    const failed = await format(root, ['tests'], { check: true });
    assert.equal(failed.length, 1);
    assert.match(failed[0].output, /part\.rs/);
    assert.deepEqual(await format(root, ['tests']), []);
    assert.equal(readFileSync(join(root, 'tests/part.rs'), 'utf8'), 'fn part() {}\n');
  },
);

test('a pinned program with other bytes is refused and leaves nothing to run', async (t) => {
  const cache = mkdtempSync(join(tmpdir(), 'canaveral-style-'));
  t.after(() => rmSync(cache, { recursive: true, force: true }));
  let requests = 0;
  const download = () => {
    requests += 1;
    return Promise.resolve(new Response('something else'));
  };
  await assert.rejects(pinnedTool('shfmt', { cache, download }), /has the digest/);
  await assert.rejects(pinnedTool('shfmt', { cache, download }), /has the digest/);
  assert.equal(requests, 2);
});

test('a cached program runs only while it is the pinned file itself', async (t) => {
  const cache = mkdtempSync(join(tmpdir(), 'canaveral-style-'));
  t.after(() => rmSync(cache, { recursive: true, force: true }));
  const sha256 = createHash('sha256').update('pinned').digest('hex');
  const table = {
    tool: {
      version: '1',
      url: 'https://example.invalid/',
      assets: { [`${process.platform}-${process.arch}`]: { file: 'tool', sha256 } },
    },
  };
  let requests = 0;
  const download = () => {
    requests += 1;
    return Promise.resolve(new Response('pinned'));
  };
  const program = await pinnedTool('tool', { cache, download, table });
  assert.equal(await pinnedTool('tool', { cache, download, table }), program);
  assert.equal(requests, 1);

  // A mode that is good already stays, so a read-only cache works.
  chmodSync(program, 0o555);
  await pinnedTool('tool', { cache, download, table });
  assert.equal(statSync(program).mode & 0o777, 0o555);

  chmodSync(program, 0o644);
  await pinnedTool('tool', { cache, download, table });
  accessSync(program, constants.X_OK);
  assert.equal(requests, 1);

  writeFileSync(program, 'changed');
  await pinnedTool('tool', { cache, download, table });
  assert.equal(readFileSync(program, 'utf8'), 'pinned');
  assert.equal(requests, 2);

  const other = join(cache, 'other');
  writeFileSync(other, 'pinned');
  rmSync(program);
  symlinkSync(other, program);
  await pinnedTool('tool', { cache, download, table });
  assert.ok(lstatSync(program).isFile());
  assert.equal(requests, 3);
});

test('a failed download is tried again and then says what failed', async (t) => {
  const cache = mkdtempSync(join(tmpdir(), 'canaveral-style-'));
  t.after(() => rmSync(cache, { recursive: true, force: true }));
  let requests = 0;
  const download = () => {
    requests += 1;
    return Promise.resolve(new Response('', { status: 503 }));
  };
  await assert.rejects(pinnedTool('shfmt', { cache, download }), /Could not download .*503/);
  assert.equal(requests, 3);
});

test('an unknown command or option is refused', async () => {
  for (const args of [[], ['tidy'], ['format', '--fix'], ['lint', '--check']]) {
    await assert.rejects(main(args), /Usage/);
  }
});
