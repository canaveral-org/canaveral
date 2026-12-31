#!/usr/bin/env node
/**
 * Builds Canaveral Console as a macOS app bundle for Apple silicon and checks
 * one. The bundle gets the linker's kind of signature, ad-hoc, with the
 * hardened runtime and the entitlements that a Developer ID signature also
 * uses, so a pull request tests the app as it will run once it is signed.
 */
import { execFileSync } from 'node:child_process';
import {
  chmodSync,
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

import { STD_NOTICES, TARGETS } from './assets.mjs';
import { dependencyClosure } from './cargo.mjs';
import { createLicenses } from './licenses.mjs';
import { ROOT, checkExecutable, checkPlatformFloor, cleanCommit } from './package.mjs';
import { developerIdAuthority, machoSignature, runCommand } from './signing.mjs';
import { rustStdNotices } from './toolchain.mjs';
import { parseVersion } from './version.mjs';

export const CONSOLE = join(ROOT, 'src/apps/console');
export const ASSETS = join(ROOT, 'tools/build/console-app');
export const ENTITLEMENTS = join(ASSETS, 'entitlements.plist');
export const TARGET = 'macos-arm64';
export const NAME = 'Canaveral Console';
export const APP = `${NAME}.app`;
export const EXECUTABLE = 'canaveral-console';
export const BUNDLE_ID = 'com.canaveral.console';
/** Every file of the bundle that is not part of its signature. */
export const FILES = [
  'Contents/Info.plist',
  `Contents/MacOS/${EXECUTABLE}`,
  'Contents/Resources/AppIcon.icns',
  'Contents/Resources/LICENSE',
  `Contents/Resources/${STD_NOTICES}`,
  'Contents/Resources/THIRD_PARTY_LICENSES.txt',
  'Contents/Resources/THIRD_PARTY_NOTICES.md',
];
const SIGNATURE_FILES = new Set([
  'Contents/_CodeSignature/CodeResources',
  'Contents/CodeResources',
]);

const USAGE = `Usage: node tools/release/console-app.mjs <command>
  build --output <new directory> [--branch <ref that must hold the commit>]
  check --app <path> [--signature adhoc|developer-id] [--without-running]
  zip --app <path> --output <directory>`;

/** The version in the Console's own manifest, which is apart from the release version of the workspace. */
export function consoleVersion(manifest = readFileSync(join(CONSOLE, 'Cargo.toml'), 'utf8')) {
  const version = /^\[package\]\n(?:(?!\[).*\n)*?version = "([^"]*)"$/m.exec(manifest)?.[1];
  if (!version) {
    throw new Error("The Console's Cargo.toml declares no version.");
  }
  if (parseVersion(version).rc !== undefined) {
    throw new Error(
      `Console version ${version} is not X.Y.Z. Its track says whether a build is a preview.`,
    );
  }
  return version;
}

/**
 * The build number of a commit: how many commits `main` had when it landed.
 * Pull requests are squashed, so a later commit of `main` always has a higher
 * one, and the same commit always has the same.
 */
export function buildNumber(commit, root = ROOT) {
  const git = (args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim();
  if (git(['rev-parse', '--is-shallow-repository']) !== 'false') {
    throw new Error(
      'The checkout is shallow, so its commits cannot be counted. Fetch the whole history.',
    );
  }
  return Number(git(['rev-list', '--count', '--first-parent', commit]));
}

/** Refuses a commit that is not one of `branch` itself, because its number belongs to another build too. */
export function checkOnBranch(commit, branch, root = ROOT) {
  const commits = execFileSync('git', ['rev-list', '--first-parent', branch, '--'], {
    cwd: root,
    encoding: 'utf8',
    maxBuffer: 1 << 28,
  });
  if (!commits.split('\n').includes(commit)) {
    throw new Error(`${commit} is not a commit of ${branch}, so its build number is not its own.`);
  }
}

const escape = (text) =>
  text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');

export function properties({ version, build, commit }) {
  return {
    CFBundleDevelopmentRegion: 'en',
    CFBundleDisplayName: NAME,
    CFBundleExecutable: EXECUTABLE,
    CFBundleIconFile: 'AppIcon',
    CFBundleIdentifier: BUNDLE_ID,
    CFBundleInfoDictionaryVersion: '6.0',
    CFBundleName: NAME,
    CFBundlePackageType: 'APPL',
    CFBundleShortVersionString: version,
    CFBundleSupportedPlatforms: ['MacOSX'],
    CFBundleVersion: String(build),
    CanaveralCommit: commit,
    LSApplicationCategoryType: 'public.app-category.developer-tools',
    LSMinimumSystemVersion: TARGETS[TARGET].macos,
    NSHighResolutionCapable: true,
    // macOS asks the person before an app may reach a machine on their network.
    NSLocalNetworkUsageDescription:
      'Canaveral Console connects to the Canaveral installation on your network.',
  };
}

export function infoPlist(build) {
  const value = (item) => {
    if (Array.isArray(item)) {
      return `<array>${item.map(value).join('')}</array>`;
    }
    return item === true ? '<true/>' : `<string>${escape(item)}</string>`;
  };
  const lines = Object.entries(properties(build)).map(
    ([key, item]) => `\t<key>${key}</key>\n\t${value(item)}\n`,
  );
  return (
    '<?xml version="1.0" encoding="UTF-8"?>\n' +
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n' +
    `<plist version="1.0">\n<dict>\n${lines.join('')}</dict>\n</plist>\n`
  );
}

/** What the executable prints for `--version`, from `Build` in the Console's `update` module. */
export const versionLine = ({ version, build, commit }) =>
  `${EXECUTABLE} ${version} (build ${build}, commit ${commit})\n`;

/** Every size that iconutil takes, from the one drawing. */
function writeIcon(output, exec) {
  const work = mkdtempSync(join(tmpdir(), 'canaveral-icon-'));
  try {
    const set = join(work, 'AppIcon.iconset');
    mkdirSync(set);
    for (const size of [16, 32, 128, 256, 512]) {
      for (const [scale, suffix] of [
        [1, ''],
        [2, '@2x'],
      ]) {
        const pixels = String(size * scale);
        exec('sips', [
          '-z',
          pixels,
          pixels,
          join(ASSETS, 'icon.png'),
          '--out',
          join(set, `icon_${size}x${size}${suffix}.png`),
        ]);
      }
    }
    exec('iconutil', ['-c', 'icns', set, '-o', output]);
  } finally {
    rmSync(work, { recursive: true });
  }
}

/** The licence files that a package for `target` carries, as name to bytes. */
export function notices(target = TARGET) {
  const own = readFileSync(join(CONSOLE, 'THIRD_PARTY_NOTICES.md'));
  const closure = dependencyClosure(CONSOLE, target, { [EXECUTABLE]: EXECUTABLE });
  return {
    LICENSE: readFileSync(join(ROOT, 'LICENSE')),
    [STD_NOTICES]: rustStdNotices(CONSOLE).bytes,
    'THIRD_PARTY_LICENSES.txt': createLicenses(closure, own.toString('utf8'), NAME),
    'THIRD_PARTY_NOTICES.md': own,
  };
}

/** Assembles `<directory>/Canaveral Console.app` around `binary` and signs it ad-hoc. */
export function assemble({ directory, binary, build, resources, exec = runCommand }) {
  const app = join(directory, APP);
  const contents = join(app, 'Contents');
  for (const name of ['MacOS', 'Resources']) {
    mkdirSync(join(contents, name), { recursive: true });
  }
  writeFileSync(join(contents, 'Info.plist'), infoPlist(build));
  copyFileSync(binary, join(contents, 'MacOS', EXECUTABLE));
  chmodSync(join(contents, 'MacOS', EXECUTABLE), 0o755);
  for (const [name, bytes] of Object.entries(resources)) {
    writeFileSync(join(contents, 'Resources', name), bytes);
  }
  writeIcon(join(contents, 'Resources', 'AppIcon.icns'), exec);
  exec('codesign', [
    '--force',
    '--options',
    'runtime',
    '--entitlements',
    ENTITLEMENTS,
    '--sign',
    '-',
    app,
  ]);
  return app;
}

function filesOf(directory, prefix = '') {
  return readdirSync(join(directory, prefix), { withFileTypes: true })
    .flatMap((entry) => {
      const path = prefix + entry.name;
      if (entry.isDirectory()) {
        return filesOf(directory, `${path}/`);
      }
      if (!entry.isFile()) {
        throw new Error(`The app contains ${path}, which is not a regular file.`);
      }
      return [path];
    })
    .toSorted();
}

/**
 * Refuses a bundle that is not a complete, runnable and correctly signed
 * Console for Apple silicon. Returns its version, build and commit.
 *
 * With `run: false` nothing of the app is executed. Every job that holds a key
 * needs that: what the app starts can outlive the check and read the key of a
 * later step.
 */
export function checkApp(
  app,
  { signature = 'adhoc', run = true, privatePaths = [homedir(), ROOT], exec = runCommand } = {},
) {
  if (!lstatSync(app).isDirectory()) {
    throw new Error(`${app} is not an app bundle.`);
  }
  const found = filesOf(app).filter((path) => !SIGNATURE_FILES.has(path));
  const missing = FILES.filter((path) => !found.includes(path));
  const extra = found.filter((path) => !FILES.includes(path));
  if (missing.length > 0) {
    throw new Error(`The app misses ${missing.join(', ')}.`);
  }
  if (extra.length > 0) {
    throw new Error(`The app contains unexpected files: ${extra.join(', ')}.`);
  }

  const plist = JSON.parse(
    exec('plutil', ['-convert', 'json', '-o', '-', join(app, 'Contents/Info.plist')]),
  );
  const build = {
    version: plist.CFBundleShortVersionString,
    build: Number(plist.CFBundleVersion),
    commit: plist.CanaveralCommit,
  };
  parseVersion(build.version);
  if (!Number.isSafeInteger(build.build) || build.build < 1) {
    throw new Error(`Build number ${plist.CFBundleVersion} is not a positive whole number.`);
  }
  if (!/^[0-9a-f]{40}$/.test(build.commit)) {
    throw new Error(`Info.plist names no commit.`);
  }
  const wanted = properties(build);
  for (const key of new Set([...Object.keys(wanted), ...Object.keys(plist)])) {
    if (JSON.stringify(plist[key]) !== JSON.stringify(wanted[key])) {
      throw new Error(
        `Info.plist has ${JSON.stringify(plist[key])} for ${key}, not ${JSON.stringify(wanted[key])}.`,
      );
    }
  }
  if (
    readFileSync(join(app, 'Contents/Resources/AppIcon.icns')).toString('latin1', 0, 4) !== 'icns'
  ) {
    throw new Error('AppIcon.icns is not an icon.');
  }

  const executable = join(app, 'Contents/MacOS', EXECUTABLE);
  const bytes = readFileSync(executable);
  checkExecutable(bytes, TARGET);
  checkPlatformFloor(EXECUTABLE, bytes, TARGET);
  for (const path of privatePaths) {
    if (bytes.includes(path)) {
      throw new Error(`${EXECUTABLE} contains a path of the build machine.`);
    }
  }

  // The version check below would find a library that only the build machine has.
  const libraries = [
    ...exec('otool', ['-L', executable]).matchAll(/^\t(.+) \(compatibility/gm),
  ].map((match) => match[1]);
  const foreign = libraries.filter((path) => !/^\/(?:System\/Library|usr\/lib)\//.test(path));
  if (libraries.length === 0 || foreign.length > 0) {
    throw new Error(
      `The app needs libraries that macOS does not have: ${foreign.join(', ') || 'none are listed'}.`,
    );
  }

  // The signature is read and verified before anything of the app runs.
  let kind = 'adhoc';
  if (machoSignature(bytes) !== 'adhoc') {
    kind = developerIdAuthority(exec, app) ? 'developer-id' : 'of someone else';
  }
  if (kind !== signature) {
    throw new Error(`The app's signature is ${kind}, not ${signature}.`);
  }
  exec('codesign', ['--verify', '--deep', '--strict', app]);
  const details = exec('codesign', ['-dv', '--verbose=2', app]);
  if (!/^CodeDirectory .* flags=0x[0-9a-f]+\([^)]*\bruntime\b[^)]*\)/m.test(details)) {
    throw new Error('The app is signed without the hardened runtime.');
  }
  if (!new RegExp(`^Identifier=${BUNDLE_ID.replaceAll('.', '\\.')}$`, 'm').test(details)) {
    throw new Error(`The app is not signed as ${BUNDLE_ID}.`);
  }
  // The Console needs no exception to the hardened runtime, so any key is a mistake.
  const entitlements = /<key>([^<]*)<\/key>/g;
  const granted = [
    ...exec('codesign', ['-d', '--entitlements', '-', '--xml', app]).matchAll(entitlements),
  ].map((match) => match[1]);
  if (granted.length > 0) {
    throw new Error(`The app has entitlements it does not need: ${granted.join(', ')}.`);
  }

  if (!run) {
    return build;
  }
  const printed = execFileSync(executable, ['--version'], {
    encoding: 'utf8',
    env: {},
    timeout: 30_000,
  });
  if (printed !== versionLine(build)) {
    throw new Error(
      `The app reports ${JSON.stringify(printed)}, not ${JSON.stringify(versionLine(build))}.`,
    );
  }
  return build;
}

export const zipName = ({ version, build }) =>
  `canaveral-console-${version}-${build}-${TARGET}.zip`;

/** The archive that a person downloads and that the updater installs. */
export function zipApp(app, directory, build, exec = runCommand) {
  const path = join(directory, zipName(build));
  exec('ditto', ['-c', '-k', '--sequesterRsrc', '--keepParent', app, path]);
  return path;
}

/** Compiles the release binary with the build number and commit in it, and without paths of this machine. */
export function compile({ build, commit }) {
  const cargoHome = process.env.CARGO_HOME ?? join(homedir(), '.cargo');
  const output = process.env.CARGO_TARGET_DIR ?? join(CONSOLE, 'target');
  execFileSync('cargo', ['build', '--release', '--locked', '--bin', EXECUTABLE], {
    cwd: CONSOLE,
    stdio: 'inherit',
    env: {
      ...process.env,
      MACOSX_DEPLOYMENT_TARGET: TARGETS[TARGET].macos,
      CANAVERAL_CONSOLE_BUILD: String(build),
      CANAVERAL_CONSOLE_COMMIT: commit,
      CARGO_ENCODED_RUSTFLAGS: [
        `--remap-path-prefix=${cargoHome}=/cargo`,
        `--remap-path-prefix=${ROOT}=/canaveral`,
        `--remap-path-prefix=${output}=/target`,
      ].join('\x1F'),
      // Either path can hold a space. The cc crate reads quotes only when it is told to.
      CC_SHELL_ESCAPED_FLAGS: '1',
      CFLAGS: `'-ffile-prefix-map=${cargoHome}=/cargo' '-ffile-prefix-map=${ROOT}=/canaveral'`,
    },
  });
  return join(output, 'release', EXECUTABLE);
}

function options(args, names) {
  const { values } = parseArgs({
    args,
    options: Object.fromEntries(names.map((name) => [name, { type: 'string' }])),
  });
  return values;
}

const commands = {
  build(args) {
    const { output, branch } = options(args, ['output', 'branch']);
    if (!output) {
      throw new Error(USAGE);
    }
    const commit = cleanCommit();
    if (branch) {
      checkOnBranch(commit, branch);
    }
    const build = { version: consoleVersion(), build: buildNumber(commit), commit };
    const directory = resolve(output);
    mkdirSync(directory);
    let binary;
    // The same command can then run again.
    try {
      binary = compile(build);
    } catch (error) {
      rmdirSync(directory);
      throw error;
    }
    const app = assemble({ directory, binary, build, resources: notices() });
    checkApp(app);
    return `Built ${app}, version ${build.version}, build ${build.build}.\n${zipApp(app, directory, build)}`;
  },
  check(args) {
    const run = !args.includes('--without-running');
    const { app, signature } = options(
      args.filter((arg) => arg !== '--without-running'),
      ['app', 'signature'],
    );
    if (!app) {
      throw new Error(USAGE);
    }
    const { version, build } = checkApp(resolve(app), { signature, run });
    return `${app} is complete${run ? ' and runs' : ''}: version ${version}, build ${build}.`;
  },
  zip(args) {
    const { app, output } = options(args, ['app', 'output']);
    if (!app || !output) {
      throw new Error(USAGE);
    }
    const plist = JSON.parse(
      runCommand('plutil', ['-convert', 'json', '-o', '-', join(app, 'Contents/Info.plist')]),
    );
    return zipApp(resolve(app), resolve(output), {
      version: plist.CFBundleShortVersionString,
      build: plist.CFBundleVersion,
    });
  },
};

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [command, ...args] = process.argv.slice(2);
  try {
    if (!Object.hasOwn(commands, command ?? '')) {
      throw new Error(USAGE);
    }
    console.log(commands[command](args));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
