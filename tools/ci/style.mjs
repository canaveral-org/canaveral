#!/usr/bin/env node
// The layout and lint rules of the repository, behind one command. The hook, CI
// and `npm run check:stack` use the same tools at the same versions.
//
//   node tools/ci/style.mjs format [--check] [path...]
//   node tools/ci/style.mjs lint [--fix] [path...]
//
// Clippy is not here, because it has to compile. The Cargo manifests hold its
// rules, and `lint` checks that every crate takes them.
import { execFile, execFileSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import {
  accessSync,
  chmodSync,
  constants,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
} from 'node:fs';
import { writeFile } from 'node:fs/promises';
import { availableParallelism, homedir } from 'node:os';
import { join, posix, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = fileURLToPath(new URL('.', import.meta.url));
const pins = JSON.parse(readFileSync(join(here, 'style-tools.json'), 'utf8'));
const maxBuffer = 64 * 1024 * 1024;
const shfmtLayout = ['-i', '2', '-ci'];

/** Each Cargo workspace. rustup picks the toolchain of the folder. */
export const rustWorkspaces = ['.', 'src/apps/console', 'src/os/connection', 'src/os/setup'];

/**
 * Lints that a workspace leaves out because its compiler does not know them.
 * Debian's Rust 1.85 builds the OS programs.
 */
const unknownLints = {
  'src/os/connection': ['unused_async_trait_impl'],
  'src/os/setup': ['unused_async_trait_impl'],
};

/** The formatter that owns a file, or undefined. A script may have no extension. */
export function formatterOf(path, source) {
  if (path.endsWith('.rs')) {
    return 'rustfmt';
  }
  if (/\.(?:mjs|jsonc?|ya?ml|toml)$/u.test(path)) {
    return 'oxfmt';
  }
  if (path.endsWith('.swift')) {
    return 'swiftformat';
  }
  return path.endsWith('.sh') || /^#!.*\b(?:ba|da)?sh\b/u.test(source) ? 'shfmt' : undefined;
}

/** The arguments that format standard input as `path`, run where the settings are. */
export function stdinArguments(formatter, path) {
  switch (formatter) {
    case 'oxfmt': {
      return ['-c', '.oxfmtrc.jsonc', '--stdin-filepath', path];
    }
    case 'shfmt': {
      return [...shfmtLayout, '--filename', path];
    }
    case 'swiftformat': {
      return ['stdin', '--stdin-path', path, '--config', '.swiftformat', '--quiet'];
    }
    default: {
      throw new Error(`No standard input form for ${formatter}`);
    }
  }
}

/** The installed path of an npm tool, or undefined before `npm run setup`. */
export function npmTool(name, root = resolve(here, '../..')) {
  const path = join(root, 'tools/ci/node_modules/.bin', name);
  return existsSync(path) ? path : undefined;
}

/** Downloads `url`, and tries again twice, because hosted runners lose connections. */
async function fetched(url, download, attempts = 3) {
  try {
    const response = await download(url, { signal: AbortSignal.timeout(120_000) });
    if (!response.ok) {
      throw new Error(`HTTP ${response.status}`);
    }
    return Buffer.from(await response.arrayBuffer());
  } catch (error) {
    if (attempts > 1) {
      return fetched(url, download, attempts - 1);
    }
    throw new Error(`Could not download ${url}: ${error.message}`, { cause: error });
  }
}

/**
 * The path of a pinned program. The first use downloads it to the user's cache,
 * which all checkouts share, and refuses bytes with another digest. Every use
 * checks the cached program and replaces one that changed.
 */
export async function pinnedTool(name, { cache, download = fetch, table = pins } = {}) {
  const { version, url, assets } = table[name];
  const asset = assets[`${process.platform}-${process.arch}`];
  if (!asset) {
    throw new Error(`${name} ${version} has no build for ${process.platform}-${process.arch}`);
  }
  const home = process.env.XDG_CACHE_HOME || join(homedir(), '.cache');
  const folder = join(cache ?? join(home, 'canaveral/style-tools'), `${name}-${version}`);
  const program = join(folder, asset.sha256.slice(0, 16), name);
  const digestOf = (bytes) => createHash('sha256').update(bytes).digest('hex');
  // A download that is no archive is the program itself.
  const expected = asset.programSha256 ?? asset.sha256;
  const cached = lstatSync(program, { throwIfNoEntry: false });
  if (cached?.isFile() && digestOf(readFileSync(program)) === expected) {
    // Only when needed, because a shared cache can be read-only.
    try {
      accessSync(program, constants.X_OK);
    } catch {
      chmodSync(program, 0o755);
    }
    return program;
  }
  const bytes = await fetched(url + asset.file, download);
  const digest = digestOf(bytes);
  if (digest !== asset.sha256) {
    throw new Error(`${asset.file} has the digest ${digest}, not ${asset.sha256}`);
  }
  // Another checkout can install it at the same moment, so the last step is a rename.
  const work = join(folder, randomUUID());
  mkdirSync(work, { recursive: true });
  try {
    const archive = join(work, asset.file);
    await writeFile(archive, bytes);
    if (asset.file.endsWith('.tar.gz')) {
      execFileSync('tar', ['-xzf', archive, '-C', work, asset.member]);
    } else if (asset.file.endsWith('.zip')) {
      execFileSync('unzip', ['-q', archive, asset.member, '-d', work]);
    }
    const unpacked = join(work, asset.member ?? asset.file);
    const unpackedDigest = digestOf(readFileSync(unpacked));
    if (unpackedDigest !== expected) {
      throw new Error(`${name} in ${asset.file} has the digest ${unpackedDigest}, not ${expected}`);
    }
    chmodSync(unpacked, 0o755);
    mkdirSync(join(folder, asset.sha256.slice(0, 16)), { recursive: true });
    renameSync(unpacked, program);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
  return program;
}

/** Every tracked or new file under `paths`, with the formatter that owns it. */
function ownedFiles(root, paths) {
  const listed = execFileSync(
    'git',
    ['ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', ...paths],
    { cwd: root, encoding: 'utf8', maxBuffer },
  );
  const names = [...new Set(listed.split('\0').slice(0, -1))];
  const owned = Map.groupBy(
    names.filter((path) => lstatSync(join(root, path), { throwIfNoEntry: false })?.isFile()),
    (path) => formatterOf(path, '') ?? formatterOf(path, readFileSync(join(root, path), 'latin1')),
  );
  return (name) => owned.get(name) ?? [];
}

function execute(command, args, cwd) {
  return new Promise((done) => {
    execFile(command, args, { cwd, encoding: 'utf8', maxBuffer }, (error, stdout, stderr) => {
      done({ command, failed: Boolean(error), output: (stdout + stderr || error?.message) ?? '' });
    });
  });
}

/** Splits `files` so that the processors share the work of a slow single-threaded tool. */
function batches(files) {
  const size = Math.max(1, Math.ceil(files.length / (availableParallelism() * 2)));
  return Array.from({ length: Math.ceil(files.length / size) }, (_, index) =>
    files.slice(index * size, (index + 1) * size),
  );
}

async function pooled(tasks) {
  const results = [];
  const queue = tasks.entries();
  await Promise.all(
    Array.from({ length: Math.max(1, Math.floor(availableParallelism() / 2)) }, async () => {
      for (const [index, task] of queue) {
        results[index] = await task();
      }
    }),
  );
  return results;
}

function requiredNpmTool(name, root) {
  const path = npmTool(name, root);
  if (!path) {
    throw new Error(`${name} is not installed. Run npm run setup.`);
  }
  return path;
}

/**
 * rustfmt with every file by name. `cargo fmt` only follows `mod`, so it misses
 * the files that a crate takes in with `include!` and those without a crate.
 */
function rustTasks(root, files, check) {
  const workspaceOf = (path) =>
    rustWorkspaces.findLast((folder) => folder !== '.' && path.startsWith(`${folder}/`)) ?? '.';
  return [...Map.groupBy(files, workspaceOf)].flatMap(([folder, owned]) => {
    const manifest = readFileSync(join(root, folder, 'Cargo.toml'), 'utf8');
    const edition = /^edition\s*=\s*"(\d{4})"/mu.exec(manifest)?.[1] ?? '2021';
    const args = ['--edition', edition, '--config', 'skip_children=true'];
    return batches(owned).map(
      (batch) => () =>
        execute(
          'rustfmt',
          [...args, ...(check ? ['--check'] : []), ...batch.map((path) => join(root, path))],
          join(root, folder),
        ),
    );
  });
}

export async function format(root, paths, { check = false } = {}) {
  const files = ownedFiles(root, paths);
  const tasks = rustTasks(root, files('rustfmt'), check);
  if (files('oxfmt').length > 0) {
    const oxfmt = requiredNpmTool('oxfmt', root);
    const mode = check ? '--list-different' : '--write';
    const args = ['-c', '.oxfmtrc.jsonc', mode, '--no-error-on-unmatched-pattern'];
    tasks.push(async () => {
      // A long expression can need a second pass before its layout is stable.
      if (!check) {
        await execute(oxfmt, [...args, ...files('oxfmt')], root);
      }
      return execute(oxfmt, [...args, ...files('oxfmt')], root);
    });
  }
  if (files('shfmt').length > 0) {
    const shfmt = await pinnedTool('shfmt');
    tasks.push(() =>
      execute(shfmt, [...shfmtLayout, check ? '-d' : '-w', ...files('shfmt')], root),
    );
  }
  if (files('swiftformat').length > 0) {
    const swiftformat = await pinnedTool('swiftformat');
    const mode = check ? ['--lint'] : [];
    tasks.push(() =>
      execute(
        swiftformat,
        [...mode, '--quiet', '--config', '.swiftformat', ...files('swiftformat')],
        root,
      ),
    );
  }
  return (await pooled(tasks)).filter((result) => result.failed);
}

/** The lint tables of a manifest, one trimmed setting per line, without comments. */
function lintTables(manifest, prefix) {
  const tables = {};
  let current;
  for (const raw of manifest.split('\n')) {
    const line = raw.trim();
    if (line.startsWith('[')) {
      current = line.startsWith(`[${prefix}lints.`) ? line.slice(prefix.length + 7, -1) : undefined;
      if (current) {
        tables[current] = [];
      }
    } else if (current && line && !line.startsWith('#')) {
      tables[current].push(line);
    }
  }
  return tables;
}

/** Why the Rust rules differ between crates, or an empty list. */
export function lintPolicyProblems(root) {
  const manifests = execFileSync('git', ['ls-files', '-z', '--', ':(glob)**/Cargo.toml'], {
    cwd: root,
    encoding: 'utf8',
  })
    .split('\0')
    .slice(0, -1);
  const rules = lintTables(readFileSync(join(root, 'Cargo.toml'), 'utf8'), 'workspace.');
  const problems = [];
  for (const path of manifests.filter((name) => name !== 'Cargo.toml')) {
    const manifest = readFileSync(join(root, path), 'utf8');
    const folder = posix.dirname(path);
    if (!rustWorkspaces.includes(folder)) {
      if (!/^\[lints\]\nworkspace = true$/mu.test(manifest)) {
        problems.push(`${path}: add [lints] with workspace = true`);
      }
      continue;
    }
    const left = unknownLints[folder] ?? [];
    const copy = lintTables(manifest, '');
    for (const [table, settings] of Object.entries(rules)) {
      const expected = settings.filter((line) => !left.includes(line.split(' ')[0]));
      if (expected.join('\n') !== (copy[table] ?? []).join('\n')) {
        problems.push(`${path}: [lints.${table}] must repeat [workspace.lints.${table}]`);
      }
    }
  }
  return problems;
}

export async function lint(root, paths, { fix = false } = {}) {
  const files = ownedFiles(root, paths);
  const scripts = files('oxfmt').filter((path) => path.endsWith('.mjs'));
  const shell = files('shfmt');
  const tasks = [];
  if (scripts.length > 0) {
    const oxlint = requiredNpmTool('oxlint', root);
    const args = ['-c', '.oxlintrc.jsonc', '--deny-warnings', ...(fix ? ['--fix'] : [])];
    tasks.push(() => execute(oxlint, [...args, ...scripts], root));
  }
  if (shell.length > 0) {
    const shellcheck = await pinnedTool('shellcheck');
    tasks.push(...batches(shell).map((batch) => () => execute(shellcheck, batch, root)));
  }
  const results = (await pooled(tasks)).filter((result) => result.failed);
  const policy = lintPolicyProblems(root);
  if (policy.length > 0) {
    results.push({ command: 'lint policy', failed: true, output: policy.join('\n') });
  }
  return results;
}

export async function main(args, { cwd = process.cwd(), log = console.log } = {}) {
  const [command, ...rest] = args;
  const flag = { format: '--check', lint: '--fix' }[command];
  const options = rest.filter((arg) => arg.startsWith('-'));
  if (!flag || options.some((option) => option !== flag)) {
    throw new Error('Usage: node tools/ci/style.mjs format [--check] | lint [--fix] [path...]');
  }
  const root = execFileSync('git', ['rev-parse', '--show-toplevel'], {
    cwd,
    encoding: 'utf8',
  }).trimEnd();
  const named = rest.filter((arg) => !arg.startsWith('-'));
  const paths = named.map((path) => relative(root, resolve(cwd, path)) || '.');
  const set = options.includes(flag);
  const failures =
    command === 'format'
      ? await format(root, paths, { check: set })
      : await lint(root, paths, { fix: set });
  for (const { command: tool, output } of failures) {
    log(`${posix.basename(tool)}:\n${output.trimEnd()}`);
  }
  const advice = command === 'format' ? 'npm run format' : 'npm run lint:fix';
  log(failures.length > 0 ? `${command}: failed. Run ${advice}.` : `${command}: passed`);
  return failures.length > 0 ? 1 : 0;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).then(
    (code) => {
      process.exitCode = code;
    },
    (error) => {
      console.error(error.message);
      process.exitCode = 1;
    },
  );
}
