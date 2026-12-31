#!/usr/bin/env node
// Local Git hooks, installed once per clone with `npm run hooks`.
// The staged and CI checks share the same file selection and validation.
import { execFileSync, spawnSync } from 'node:child_process';
import {
  accessSync,
  closeSync,
  constants,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { createRequire } from 'node:module';
import { homedir, tmpdir } from 'node:os';
import { delimiter, join, posix, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { formatterOf, npmTool, pinnedTool, stdinArguments } from './style.mjs';

// The rules that seventwo-studio/.github's pr-message action applies to every
// commit in a pull request (its policy.mjs). A message must pass both.
export const RULES = [
  /^(?:Merge [^\r\n]+|[a-z]+(?:\([^)\r\n]+\))?!?: [^\r\n]{1,72}|Revert "[^"\r\n]{1,72}")(?:\r?\n|$)/u,
  /^(?:[a-z]+(?:\([^)\r\n]+\))?!?: [^\r\n]{1,72}|Revert "[^"\r\n]{1,72}")(?:\r?\n\r?\n[\s\S]+)?\r?\n?$/u,
];
export const MAX_STAGED_BYTES = 5 * 1024 * 1024;

/** Why a commit message would fail the PR message policy, or undefined when it passes. */
export function commitMessageProblem(message) {
  if (!message.isWellFormed() || Buffer.byteLength(message, 'utf8') > 65_536) {
    return 'the message must be well-formed text within 64 KiB.';
  }
  if (RULES.every((rule) => rule.test(message))) {
    return;
  }
  const [subject = '', second] = message.split(/\r?\n/u);
  if (subject.startsWith('Merge ')) {
    return 'merge commits need a conventional message too: git merge -m "chore: merge main into <branch>" (or edit the message when you conclude the merge).';
  }
  if (/^(?:fixup|squash|amend)! /u.test(subject)) {
    return 'fixup! and squash! commits are pushed as they are here (no rebasing); write a conventional subject instead.';
  }
  const match = /^([a-z]+(?:\([^)\r\n]+\))?!?: )(.*)$/u.exec(subject);
  if (!match) {
    return 'the subject must read "type: summary" or "type(scope): summary" with a lowercase type, for example "fix: reject expired leases".';
  }
  if (!match[2].trim()) {
    return 'add a summary after the type and colon.';
  }
  const length = [...match[2]].length;
  if (length > 72) {
    return `the summary has ${length} characters; keep it to 72.`;
  }
  if (second !== undefined && second !== '') {
    return 'leave a blank line between the subject and the body.';
  }
  return 'the message does not match the conventional commit rules.';
}

const MAX_BUFFER = 32 * 1024 * 1024;
const gitEnv = { ...process.env, GIT_OPTIONAL_LOCKS: '0' };
const STYLE_CONFIG = ['.oxfmtrc.jsonc', '.oxlintrc.jsonc', '.shellcheckrc', '.swiftformat'];
const RUST_CONFIG = [
  'Cargo.toml',
  'rust-toolchain.toml',
  'rust-toolchain',
  'rustfmt.toml',
  '.rustfmt.toml',
].map((name) => `:(glob)**/${name}`);
const ACTION_CONFIG = ['.github/actionlint.yaml', '.github/actionlint.yml'];
const WORKFLOW = /^\.github\/workflows\/[^/]+\.ya?ml$/u;

// Node sometimes never closes a pipe that carries a large input, and then the
// child waits for its end forever. A file always ends.
function withInput(input, start) {
  if (input === undefined) {
    return start('pipe');
  }
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-input-'));
  let file;
  try {
    const path = join(directory, 'input');
    writeFileSync(path, input, { mode: 0o600 });
    file = openSync(path, 'r');
    return start(file);
  } finally {
    if (file !== undefined) {
      closeSync(file);
    }
    rmSync(directory, { recursive: true, force: true });
  }
}

function git(root, args, { input, ...options } = {}) {
  return withInput(input, (stdin) =>
    execFileSync('git', args, {
      cwd: root,
      env: gitEnv,
      encoding: 'utf8',
      maxBuffer: MAX_BUFFER,
      stdio: [stdin, 'pipe', 'inherit'],
      ...options,
    }),
  );
}

function findTool(name) {
  const dirs = [...(process.env.PATH ?? '').split(delimiter), join(homedir(), '.cargo', 'bin')];
  for (const dir of dirs.filter(Boolean)) {
    const path = resolve(dir, name);
    try {
      accessSync(path, constants.X_OK);
      return path;
    } catch (error) {
      if (!['ENOENT', 'ENOTDIR', 'EACCES'].includes(error.code)) {
        throw error;
      }
    }
  }
}

function nulList(output) {
  return output.split('\0').slice(0, -1);
}

function changedFiles(root, diff) {
  const entries = nulList(
    git(root, ['diff', ...diff, '--raw', '--no-abbrev', '--no-renames', '-z', '--']),
  );
  const files = [];
  for (let i = 0; i < entries.length; i += 2) {
    const [, mode, , id] = entries[i].split(' ');
    files.push({ mode, id, path: entries[i + 1] });
  }
  return files;
}

function blob(root, id) {
  return git(root, ['cat-file', 'blob', id], { encoding: null });
}

// Ask Git to check out just the regular files a tool needs. CI reads a
// temporary index for the proposed tree. Neither mode touches local edits.
function checkout(root, directory, env, paths) {
  const entries = nulList(git(root, ['ls-files', '--stage', '-z', '--', ...paths], { env }));
  const files = entries
    .filter((entry) => /^100[0-7]{3} [0-9a-f]+ 0\t/.test(entry))
    .map((entry) => entry.slice(entry.indexOf('\t') + 1));
  if (files.length > 0) {
    git(root, ['checkout-index', `--prefix=${directory}/`, '-z', '--stdin'], {
      env,
      input: `${files.join('\0')}\0`,
    });
  }
}

function eolProblems(root, diff, env, merge) {
  const result = spawnSync('git', ['diff', ...diff, '--no-ext-diff', '--check', '--'], {
    cwd: root,
    env,
    encoding: 'utf8',
    maxBuffer: MAX_BUFFER,
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status === 0) {
    return [];
  }
  if (result.status !== 2 && result.status !== 3) {
    throw new Error(result.stderr.trim() || 'git diff --check failed');
  }
  const reports = result.stdout.split('\n').filter((line) => /^.+:\d+: /u.test(line));
  const entries = merge
    ? reports.filter((line) => line.endsWith(': leftover conflict marker'))
    : reports;
  return entries.length > 0
    ? [
        `${merge ? 'conflict markers' : 'whitespace errors or conflict markers'}:\n${entries.join(
          '\n',
        )}`,
      ]
    : [];
}

function run(command, args, directory, input) {
  const result = withInput(input, (stdin) =>
    spawnSync(command, args, {
      cwd: directory,
      stdio: [stdin, 'pipe', 'pipe'],
      encoding: 'utf8',
      maxBuffer: MAX_BUFFER,
      timeout: 15_000,
    }),
  );
  if (result.error) {
    throw result.error;
  }
  return result;
}

// The Cargo workspace a source belongs to, from the manifests in the snapshot.
// Running rustfmt there makes rustup and rustfmt read that workspace's files.
function rustWorkspace(directory, path) {
  let folder = path;
  do {
    folder = posix.dirname(folder);
    const manifest = join(directory, folder, 'Cargo.toml');
    const source = existsSync(manifest) ? readFileSync(manifest, 'utf8') : '';
    if (/^\[workspace\]/mu.test(source)) {
      const edition = /^edition\s*=\s*"(\d{4})"/mu.exec(source)?.[1];
      return { cwd: join(directory, folder), edition: edition ?? '2021' };
    }
  } while (folder !== '.');
  return { cwd: directory, edition: '2021' };
}

function dependency(path) {
  const require = createRequire(path);
  try {
    return require.resolve('yaml');
  } catch (error) {
    if (error.code !== 'MODULE_NOT_FOUND') {
      throw error;
    }
  }
}

/**
 * The program and arguments that format standard input as one file, with its
 * folder in the snapshot. Returns undefined after reporting a missing program.
 * CI formats only Rust here, because it checks the layout of every file itself.
 */
async function formatCommand(root, directory, path, formatter, missing) {
  if (formatter === 'rustfmt') {
    const command = findTool('rustfmt');
    if (!command) {
      missing('rustfmt', 'Install Rust with the repository toolchain and rustfmt component.');
      return;
    }
    const { cwd, edition } = rustWorkspace(directory, path);
    const args = ['--edition', edition, '--color', 'never', '--config', 'skip_children=true'];
    return { command, args, cwd };
  }
  const command = await styleTool(root, formatter, missing);
  return command && { command, args: stdinArguments(formatter, path), cwd: directory };
}

async function styleTool(root, name, missing) {
  if (name.startsWith('ox')) {
    const path = npmTool(name, root);
    if (!path) {
      missing(name, 'Run npm run setup.');
    }
    return path;
  }
  try {
    return await pinnedTool(name);
  } catch (error) {
    missing(name, error.message);
  }
}

/** What oxlint and ShellCheck say about the staged files, checked in the snapshot. */
async function lintProblems(root, directory, snapshot, contents, missing) {
  const paths = [...contents.keys()];
  const scripts = paths.filter((path) => path.endsWith('.mjs'));
  const shell = paths.filter((path) => formatterOf(path, contents.get(path)) === 'shfmt');
  if (shell.length > 0) {
    // ShellCheck reads the files that a script sources.
    checkout(root, directory, snapshot, [':(glob)**/*.sh', ':(exclude,glob).git/**']);
  }
  for (const path of [...scripts, ...shell]) {
    mkdirSync(join(directory, posix.dirname(path)), { recursive: true });
    writeFileSync(join(directory, path), contents.get(path));
  }
  if (scripts.length > 0) {
    // Its settings can name plugins to load, so only the checkout's own copy counts.
    copyFileSync(join(root, '.oxlintrc.jsonc'), join(directory, '.oxlintrc.jsonc'));
  }
  const problems = [];
  for (const [name, args, files] of [
    ['oxlint', ['-c', '.oxlintrc.jsonc', '--deny-warnings'], scripts],
    ['shellcheck', [], shell],
  ]) {
    const command = files.length > 0 && (await styleTool(root, name, missing));
    if (command) {
      const result = run(command, [...args, ...files], directory);
      if (result.status !== 0) {
        problems.push(`${name}:\n${(result.stdout + result.stderr).trim()}`);
      }
    }
  }
  return problems;
}

async function changeProblems(root, { diff, head, warn }) {
  const merge =
    !head &&
    existsSync(resolve(root, git(root, ['rev-parse', '--git-path', 'MERGE_HEAD']).trimEnd()));
  const env = head ? { ...gitEnv, GIT_ATTR_SOURCE: head } : gitEnv;
  // Avoid formatting incoming merge changes. The resulting revision is checked in CI.
  if (merge) {
    return eolProblems(root, diff, env, true);
  }
  const changed = changedFiles(root, diff);
  if (changed.length === 0) {
    return eolProblems(root, diff, env, false);
  }

  const directory = mkdtempSync(join(tmpdir(), 'canaveral-staged-'));
  try {
    const snapshot = head ? { ...env, GIT_INDEX_FILE: join(directory, 'proposed.index') } : env;
    if (head) {
      git(root, ['read-tree', head], { env: snapshot });
    }
    const problems = [];
    const missing = (name, install) => {
      const problem = `${name} is required for these files. ${install}`;
      if (head || name === 'rustfmt') {
        problems.push(problem);
      } else {
        warn(`pre-commit: skipping ${name}. ${install}`);
      }
    };

    const files = changed.filter((file) => file.mode !== '000000' && file.mode !== '160000');
    const sizes =
      files.length > 0
        ? git(root, ['cat-file', '--batch-check=%(objectsize)'], {
            input: files.map((file) => `${file.id}\n`).join(''),
          })
            .trimEnd()
            .split('\n')
            .map(Number)
        : [];
    const text = files.filter((file, i) => {
      if (!Number.isFinite(sizes[i])) {
        throw new TypeError(`Cannot read Git object for ${file.path}`);
      }
      if (sizes[i] > MAX_STAGED_BYTES) {
        problems.push(
          `${file.path} is ${(sizes[i] / 1_048_576).toFixed(
            1,
          )} MiB; build output, disk images and other large artifacts do not belong in Git.`,
        );
        return false;
      }
      return file.mode !== '120000';
    });

    const configured = existsSync(join(root, '.oxfmtrc.jsonc'));
    const original = !head && git(root, ['write-tree']).trim();
    checkout(root, directory, snapshot, [...RUST_CONFIG, ...STYLE_CONFIG]);

    const updates = new Map();
    const contents = new Map();
    const reported = new Set();
    const missingOnce = (name, install) => {
      if (!reported.has(name)) {
        reported.add(name);
        missing(name, install);
      }
    };
    for (const file of text) {
      const bytes = blob(root, file.id);
      if (bytes.includes(0) && !/\.(?:rs|json|ya?ml|toml)$/iu.test(file.path)) {
        continue;
      }
      const source = bytes.toString('utf8');
      contents.set(file.path, source);
      const formatter = formatterOf(file.path, source);
      if (!formatter || (formatter !== 'rustfmt' && (head || !configured))) {
        continue;
      }
      const tool = await formatCommand(root, directory, file.path, formatter, missingOnce);
      if (!tool) {
        continue;
      }
      let result = run(tool.command, tool.args, tool.cwd, source);
      if (result.status === 0 && result.stdout !== source && formatter === 'oxfmt') {
        // A long expression can need a second pass before its layout is stable.
        result = run(tool.command, tool.args, tool.cwd, result.stdout);
      }
      if (result.status !== 0) {
        problems.push(
          `${file.path} could not be formatted with ${formatter}:\n${result.stderr.trim()}`,
        );
      } else if (result.stdout !== source) {
        if (head) {
          problems.push(`${file.path} is not ${formatter}-formatted.`);
        } else {
          contents.set(file.path, result.stdout);
          updates.set(file.path, result.stdout);
        }
      }
    }
    if (!head && configured) {
      problems.push(...(await lintProblems(root, directory, snapshot, contents, missingOnce)));
    }

    let checkEnv = env;
    const entries = [];
    if (updates.size > 0) {
      checkEnv = { ...env, GIT_INDEX_FILE: join(directory, 'formatted.index') };
      git(root, ['read-tree', original], { env: checkEnv });
      for (const file of text.filter((file) => updates.has(file.path))) {
        const id = git(root, ['hash-object', '-w', '--stdin'], {
          input: updates.get(file.path),
        }).trim();
        entries.push(`${file.mode} ${id}\t${file.path}\0`);
      }
      git(root, ['update-index', '-z', '--index-info'], { env: checkEnv, input: entries.join('') });
    }

    problems.push(...eolProblems(root, diff, checkEnv, false));
    const scanner = join(root, 'tools/ci/check-no-python.mjs');
    const violations = existsSync(scanner)
      ? (await import(pathToFileURL(scanner).href)).violations
      : () => [];
    const yaml =
      text.some((file) => /\.ya?ml$/iu.test(file.path)) &&
      dependency(join(root, 'tools/ci/package.json'));
    const yq = text.some((file) => /\.toml$/iu.test(file.path)) && findTool('yq');
    if (!yaml && text.some((file) => /\.ya?ml$/iu.test(file.path))) {
      missing('YAML parser', 'Run npm --prefix tools/ci ci.');
    }
    if (!yq && text.some((file) => /\.toml$/iu.test(file.path))) {
      missing('TOML parser', 'Install Mike Farah yq v4.');
    }
    const parseYaml = yaml && createRequire(import.meta.url)(yaml).parseAllDocuments;
    for (const file of text) {
      const source = contents.get(file.path) ?? '';
      for (const reason of violations(file.path, source)) {
        problems.push(`${file.path}: ${reason} (see npm run check:no-python)`);
      }
      if (/\.json$/iu.test(file.path)) {
        try {
          JSON.parse(source);
        } catch {
          problems.push(`${file.path}: invalid JSON.`);
        }
      }
      if (
        parseYaml &&
        /\.ya?ml$/iu.test(file.path) &&
        parseYaml(source).some((doc) => doc.errors.length)
      ) {
        problems.push(`${file.path}: invalid YAML.`);
      }
      if (
        yq &&
        /\.toml$/iu.test(file.path) &&
        run(yq, ['-p=toml', '.', '-'], directory, source).status !== 0
      ) {
        problems.push(`${file.path}: TOML parser rejected the file.`);
      }
    }

    const workflows = text.filter((file) => WORKFLOW.test(file.path));
    const actionlint = workflows.length > 0 && findTool('actionlint');
    if (workflows.length > 0 && !actionlint) {
      missing('actionlint', 'Install the actionlint version used by CI.');
    }
    // Without ShellCheck, actionlint skips the shell in run: steps without an error.
    const shellcheck = workflows.length > 0 && findTool('shellcheck');
    if (workflows.length > 0 && !shellcheck) {
      missing('ShellCheck', 'Install ShellCheck so actionlint checks the shell in run: steps.');
    }
    if (actionlint) {
      // actionlint uses project metadata to resolve local actions and reusable workflows.
      mkdirSync(join(directory, '.git'));
      checkout(root, directory, snapshot, [
        '.github/workflows',
        ...ACTION_CONFIG,
        ':(glob)**/action.yml',
        ':(glob)**/action.yaml',
      ]);
      const result = run(
        actionlint,
        [`-shellcheck=${shellcheck || ''}`, '-pyflakes=', ...workflows.map((file) => file.path)],
        directory,
      );
      if (result.status !== 0) {
        problems.push(`actionlint:\n${(result.stdout + result.stderr).trim()}`);
      }
    }

    if (problems.length === 0 && entries.length > 0) {
      if (git(root, ['write-tree']).trim() !== original) {
        throw new Error('Staged files changed during validation. Retry the commit.');
      }
      git(root, ['update-index', '-z', '--index-info'], { input: entries.join('') });
      for (const path of updates.keys()) {
        warn(`pre-commit: formatted the Git index for ${path}. Working-tree bytes were preserved.`);
      }
    }
    return problems;
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

export function preCommitProblems(root, { warn = console.error } = {}) {
  return changeProblems(root, { diff: ['--cached'], warn });
}
export async function main(
  hook,
  args,
  { root = git(process.cwd(), ['rev-parse', '--show-toplevel']).trim(), log = console.error } = {},
) {
  if (hook === 'commit-msg') {
    const problem = commitMessageProblem(readFileSync(resolve(root, args[0]), 'utf8'));
    if (problem) {
      log(
        `commit-msg: ${problem}\nThe PR message policy checks every commit in a pull request against the same rules.`,
      );
    }
    return problem ? 1 : 0;
  }
  if (hook === 'pre-commit') {
    const problems = await preCommitProblems(root, { warn: log });
    for (const problem of problems) {
      log(`pre-commit: ${problem}`);
    }
    if (problems.length > 0) {
      log('pre-commit: fix these and commit again rather than bypassing the hook.');
    }
    return problems.length > 0 ? 1 : 0;
  }
  if (hook === 'check-diff' && args.length === 2) {
    const [base, head] = args.map((ref) =>
      git(root, ['rev-parse', '--verify', '--end-of-options', `${ref}^{tree}`]).trim(),
    );
    const problems = await changeProblems(root, { diff: [base, head], head, warn: log });
    for (const problem of problems) {
      log(`check-diff: ${problem}`);
    }
    if (problems.length === 0) {
      log('check-diff: passed');
    }
    return problems.length > 0 ? 1 : 0;
  }
  throw new Error(
    'Usage: node tools/ci/githooks.mjs commit-msg <message-file> | pre-commit | check-diff <base> <head>',
  );
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv[2], process.argv.slice(3)).then(
    (code) => {
      process.exitCode = code;
    },
    (error) => {
      console.error(error.message);
      process.exitCode = 1;
    },
  );
}
