#!/usr/bin/env node
/**
 * Builds Canaveral Console as a Debian package and checks one. It runs on the
 * Linux distribution and architecture that the package is for: the package
 * depends on the versions of the libraries it was linked with there.
 */
import { execFileSync } from 'node:child_process';
import {
  chmodSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

import { STD_NOTICES } from './assets.mjs';
import {
  ASSETS,
  BUNDLE_ID,
  EXECUTABLE,
  NAME,
  buildNumber,
  compile,
  consoleVersion,
  notices,
  versionLine,
} from './console-app.mjs';
import { ROOT, checkExecutable, cleanCommit } from './package.mjs';
import { parseVersion } from './version.mjs';

/** The name of the package. A newer package of the same name replaces it. */
export const PACKAGE = EXECUTABLE;
/** Debian's architectures and the release targets they are. */
export const ARCHITECTURES = { amd64: 'linux-x86_64', arm64: 'linux-arm64' };
/**
 * What GPUI opens at run time, which no tool can read from the executable. Mesa
 * brings a software driver, so a machine without a graphics card works too.
 * `fontconfig-config` says where fonts are and brings one: GPUI has none.
 */
const OPENED = [
  'fontconfig-config',
  'libegl1',
  'libvulkan1',
  'libwayland-client0',
  'libwayland-egl1',
  'mesa-vulkan-drivers | vulkan-icd',
];
const DOCS = `usr/share/doc/${PACKAGE}`;
const ENTRY = `usr/share/applications/${BUNDLE_ID}.desktop`;
const ICON = `usr/share/icons/hicolor/scalable/apps/${BUNDLE_ID}.svg`;
/** Every file of the package. */
export const FILES = [
  `usr/bin/${EXECUTABLE}`,
  ENTRY,
  `${DOCS}/${STD_NOTICES}`,
  `${DOCS}/THIRD_PARTY_LICENSES.txt`,
  `${DOCS}/THIRD_PARTY_NOTICES.md`,
  `${DOCS}/copyright`,
  ICON,
];

const USAGE = `Usage: node tools/release/console-deb.mjs <command>
  build --output <new directory>
  check --package <path>`;

const run = (command, args, options) =>
  execFileSync(command, args, {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'inherit'],
    ...options,
  });
const temporary = (use) => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-console-deb-'));
  try {
    return use(directory);
  } finally {
    rmSync(directory, { recursive: true });
  }
};

export const architecture = () => run('dpkg', ['--print-architecture']).trim();
/** A higher build number is a newer package, so an upgrade needs no more than this. */
export const packageVersion = ({ version, build }) => `${version}-${build}`;
export const packageName = (build, arch) => `${PACKAGE}_${packageVersion(build)}_${arch}.deb`;

/** What the package needs installed: the linked libraries as dpkg knows them, and those opened at run time. */
export function dependencies(binary) {
  return temporary((directory) => {
    mkdirSync(join(directory, 'debian'));
    writeFileSync(
      join(directory, 'debian/control'),
      `Source: ${PACKAGE}\n\nPackage: ${PACKAGE}\nArchitecture: any\n`,
    );
    const linked = /^shlibs:Depends=(.+)$/m.exec(
      run('dpkg-shlibdeps', ['-O', `-e${resolve(binary)}`], { cwd: directory }),
    )?.[1];
    if (!linked) {
      throw new Error('dpkg-shlibdeps names no library that the Console is linked with.');
    }
    return [...new Set([...linked.split(', '), ...OPENED])].toSorted();
  });
}

function control(build, { arch, depends, kilobytes }) {
  return {
    Package: PACKAGE,
    Version: packageVersion(build),
    Architecture: arch,
    Maintainer: 'Canaveral <https://github.com/canaveralhq/canaveral>',
    'Installed-Size': String(kilobytes),
    Depends: depends.join(', '),
    Section: 'admin',
    Priority: 'optional',
    Homepage: 'https://github.com/canaveralhq/canaveral',
    'Canaveral-Commit': build.commit,
    Description: `${NAME}, the desktop application of Canaveral\n It shows and changes what runs on a Canaveral installation, and shares its\n sign-ins with the canaveral command.`,
  };
}

/** Assembles the package around `binary` in `directory`. `time` dates every file, so the same build gives the same package. */
export function assemble({ directory, binary, build, resources, time, arch = architecture() }) {
  return temporary((root) => {
    // The umask of the person who builds does not decide who can read the files.
    const folder = (path) => mkdirSync(path, { recursive: true, mode: 0o755 });
    const write = (path, bytes, mode = 0o644) => {
      folder(dirname(join(root, path)));
      writeFileSync(join(root, path), bytes);
      chmodSync(join(root, path), mode);
    };
    const { LICENSE, ...documents } = resources;
    write(`usr/bin/${EXECUTABLE}`, readFileSync(binary), 0o755);
    write(ENTRY, readFileSync(join(ASSETS, `${BUNDLE_ID}.desktop`)));
    write(ICON, readFileSync(join(ASSETS, 'icon.svg')));
    write(`${DOCS}/copyright`, LICENSE);
    for (const [name, bytes] of Object.entries(documents)) {
      write(`${DOCS}/${name}`, bytes);
    }
    const kilobytes = FILES.reduce(
      (sum, path) => sum + Math.ceil(lstatSync(join(root, path)).size / 1024),
      0,
    );
    const fields = control(build, { arch, depends: dependencies(binary), kilobytes });
    write(
      'DEBIAN/control',
      Object.entries(fields)
        .map(([key, value]) => `${key}: ${value}\n`)
        .join(''),
    );
    run('chmod', ['-R', 'u=rwX,go=rX', root]);
    const path = join(directory, packageName(build, arch));
    run('dpkg-deb', ['--root-owner-group', '-Zxz', '--build', root, path], {
      env: { ...process.env, SOURCE_DATE_EPOCH: String(time) },
    });
    return path;
  });
}

/** Runs the program and refuses one that is not this build. */
export function checkProgram(executable, build) {
  const printed = run(executable, ['--version'], { env: {}, timeout: 30_000 });
  if (printed !== versionLine(build)) {
    throw new Error(
      `The package reports ${JSON.stringify(printed)}, not ${JSON.stringify(versionLine(build))}.`,
    );
  }
}

/** Refuses a package that is not a complete Console that runs here. Returns its version, build and commit. */
export function checkDeb(path, { privatePaths = [homedir(), ROOT] } = {}) {
  const field = (name) => run('dpkg-deb', ['--field', path, name]).trimEnd();
  const [, version, number] = /^(.+)-(\d+)$/.exec(field('Version')) ?? [];
  const build = { version, build: Number(number), commit: field('Canaveral-Commit') };
  if (!version || build.build < 1) {
    throw new Error(`Package version ${field('Version')} is not X.Y.Z-BUILD.`);
  }
  parseVersion(version);
  if (!/^[0-9a-f]{40}$/.test(build.commit)) {
    throw new Error('The package names no commit.');
  }
  if (field('Package') !== PACKAGE) {
    throw new Error(
      `The package is called ${field('Package')}, not ${PACKAGE}, so it would not replace an earlier one.`,
    );
  }
  const arch = field('Architecture');
  if (!Object.hasOwn(ARCHITECTURES, arch)) {
    throw new Error(`The package is for ${arch}.`);
  }

  // `drwxr-xr-x root/root 0 2026-12-28 10:00 ./usr/`
  const entries = run('dpkg-deb', ['--contents', path])
    .trimEnd()
    .split('\n')
    .map((line) => /^(\S+) (\S+) +\S+ \S+ \S+ \.\/(.*)$/.exec(line)?.slice(1) ?? [line]);
  for (const [mode, owner, name] of entries) {
    const wanted = mode[0] === 'd' || name === `usr/bin/${EXECUTABLE}` ? 'rwxr-xr-x' : 'rw-r--r--';
    if (!'d-'.includes(mode[0]) || mode.slice(1) !== wanted || owner !== 'root/root') {
      throw new Error(`The package has ${name ?? 'an entry'} as ${mode} of ${owner}.`);
    }
  }
  const found = entries.filter(([mode]) => mode[0] === '-').map(([, , name]) => name);
  const missing = FILES.filter((file) => !found.includes(file));
  const extra = found.filter((file) => !FILES.includes(file));
  if (missing.length > 0) {
    throw new Error(`The package misses ${missing.join(', ')}.`);
  }
  if (extra.length > 0) {
    throw new Error(`The package contains unexpected files: ${extra.join(', ')}.`);
  }

  return temporary((directory) => {
    run('dpkg-deb', ['--raw-extract', path, directory]);
    // A script would run as root on every machine that installs the package.
    const scripts = readdirSync(join(directory, 'DEBIAN')).filter((name) => name !== 'control');
    if (scripts.length > 0) {
      throw new Error(`The package carries ${scripts.join(', ')}.`);
    }
    const executable = join(directory, `usr/bin/${EXECUTABLE}`);
    const bytes = readFileSync(executable);
    checkExecutable(bytes, ARCHITECTURES[arch]);
    for (const text of privatePaths) {
      if (bytes.includes(text)) {
        throw new Error(`${EXECUTABLE} contains a path of the build machine.`);
      }
    }
    const wanted = dependencies(executable).join(', ');
    if (field('Depends') !== wanted) {
      throw new Error(`The package depends on ${field('Depends')}, not ${wanted}.`);
    }
    checkProgram(executable, build);
    return build;
  });
}

const commands = {
  build(output) {
    const commit = cleanCommit();
    const build = { version: consoleVersion(), build: buildNumber(commit), commit };
    const directory = resolve(output);
    const arch = architecture();
    mkdirSync(directory);
    try {
      const time = run('git', ['show', '--no-patch', '--format=%ct', commit], { cwd: ROOT }).trim();
      const path = assemble({
        directory,
        binary: compile(build),
        build,
        resources: notices(ARCHITECTURES[arch]),
        time,
        arch,
      });
      checkDeb(path);
      return `Built ${path}`;
    } catch (error) {
      // The same command can then run again, and no package that failed its check is left.
      rmSync(directory, { recursive: true, force: true });
      throw error;
    }
  },
  check(path) {
    const { version, build } = checkDeb(resolve(path));
    return `${path} is complete and runs: version ${version}, build ${build}.`;
  },
};

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [command, ...args] = process.argv.slice(2);
  const option = { build: 'output', check: 'package' }[command];
  try {
    const value =
      option && parseArgs({ args, options: { [option]: { type: 'string' } } }).values[option];
    if (!value) {
      throw new Error(USAGE);
    }
    console.log(commands[command](value));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
