/** The package itself, with the real dpkg tools and compiler. These need a Debian or Ubuntu system. */
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { versionLine } from './console-app.mjs';
import { architecture, assemble, checkDeb, checkProgram } from './console-deb.mjs';

const debian =
  spawnSync('dpkg-shlibdeps', ['--version']).status !== 0 &&
  'building a Debian package needs dpkg-dev';
const BUILD = { version: '1.2.3', build: 9, commit: 'a'.repeat(40) };
const RESOURCES = {
  LICENSE: 'licence',
  'RUST_STD_NOTICES.html': 'std',
  'THIRD_PARTY_LICENSES.txt': 'packages',
  'THIRD_PARTY_NOTICES.md': 'notices',
};
// In the past, as a commit is: dpkg-deb only dates back files that are newer.
const TIME = 1_700_000_000;
const temporary = (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-console-deb-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
};

/** A real program that answers `--version` as the Console does. */
function program(directory, prints) {
  const source = join(directory, 'program.c');
  const output = join(directory, 'program');
  writeFileSync(
    source,
    `#include <stdio.h>\nint main(void) { fputs(${JSON.stringify(prints)}, stdout); return 0; }\n`,
  );
  execFileSync('cc', ['-o', output, source]);
  return output;
}
const make = (directory, build = BUILD, prints = versionLine(build)) =>
  assemble({
    directory,
    binary: program(directory, prints),
    build,
    resources: RESOURCES,
    time: TIME,
  });

test('a package is complete, depends on what the Console uses and runs', { skip: debian }, (t) => {
  const path = make(temporary(t));
  assert.match(path, new RegExp(`/canaveral-console_1\\.2\\.3-9_${architecture()}\\.deb$`));
  assert.deepEqual(checkDeb(path), BUILD);
  const depends = execFileSync('dpkg-deb', ['--field', path, 'Depends'], { encoding: 'utf8' });
  assert.match(depends, /\blibc6 \(>= 2\.\d+\)/);
  assert.match(depends, /mesa-vulkan-drivers \| vulkan-icd/);
  // A machine without a desktop has neither a font nor the Wayland side of OpenGL.
  for (const name of ['fontconfig-config', 'libwayland-egl1']) {
    assert.ok(depends.trim().split(', ').includes(name), name);
  }
  // The same build gives the same bytes.
  assert.ok(readFileSync(make(temporary(t))).equals(readFileSync(path)));
});

test('a newer build replaces an older one and leaves the sign-ins alone', { skip: debian }, (t) => {
  const root = temporary(t);
  const admin = join(root, 'var/lib/dpkg');
  execFileSync('mkdir', [
    '-p',
    join(admin, 'updates'),
    join(admin, 'info'),
    join(root, 'home/ada/.local/state/canaveral-core'),
  ]);
  writeFileSync(join(admin, 'status'), '');
  const store = join(root, 'home/ada/.local/state/canaveral-core/profiles.json');
  writeFileSync(store, 'sign-ins', { mode: 0o600 });
  // Neither root rights nor this system's packages: a database of its own.
  const dpkg = (...args) =>
    execFileSync(
      'dpkg',
      [
        `--root=${root}`,
        '--force-not-root,depends,bad-path',
        `--log=${join(root, 'log')}`,
        ...args,
      ],
      { encoding: 'utf8', stdio: 'pipe' },
    );
  // Build 10 is newer than build 9, although it sorts before it as text.
  for (const build of [9, 10]) {
    dpkg('--install', make(temporary(t), { ...BUILD, build }));
  }
  assert.match(dpkg('--status', 'canaveral-console'), /^Version: 1\.2\.3-10$/m);
  checkProgram(join(root, 'usr/bin/canaveral-console'), { ...BUILD, build: 10 });
  dpkg('--remove', 'canaveral-console');
  assert.equal(readFileSync(store, 'utf8'), 'sign-ins');
});

test('a package that is incomplete or wrong is refused', { skip: debian }, (t) => {
  assert.throws(
    () => checkDeb(make(temporary(t), BUILD, versionLine({ ...BUILD, build: 8 }))),
    /The package reports .*build 8/,
  );
  assert.throws(
    () =>
      checkDeb(make(temporary(t), BUILD, `${versionLine(BUILD)}/home/builder/src`), {
        privatePaths: ['/home/builder'],
      }),
    /path of the build machine/,
  );
  const original = make(temporary(t));
  const changed = (change) => {
    const directory = temporary(t);
    const content = join(directory, 'content');
    const path = join(directory, 'changed.deb');
    execFileSync('dpkg-deb', ['--raw-extract', original, content]);
    change(content);
    execFileSync('dpkg-deb', ['--root-owner-group', '--build', content, path], { stdio: 'pipe' });
    return () => checkDeb(path);
  };
  const field = (from, to) => (content) =>
    writeFileSync(
      join(content, 'DEBIAN/control'),
      readFileSync(join(content, 'DEBIAN/control'), 'utf8').replace(from, to),
    );
  assert.throws(
    changed((content) =>
      rmSync(join(content, 'usr/share/applications/com.canaveral.console.desktop')),
    ),
    /misses usr\/share\/applications/,
  );
  assert.throws(
    changed((content) => writeFileSync(join(content, 'usr/bin/other'), '', { mode: 0o755 })),
    /usr\/bin\/other/,
  );
  assert.throws(
    changed((content) => chmodSync(join(content, 'usr/bin/canaveral-console'), 0o4755)),
    /-rwsr-xr-x/,
  );
  assert.throws(
    changed((content) =>
      writeFileSync(join(content, 'DEBIAN/postinst'), '#!/bin/sh\n', { mode: 0o755 }),
    ),
    /carries postinst/,
  );
  assert.throws(changed(field(/^Depends: .*$/m, 'Depends: libc6')), /depends on libc6, not/);
  assert.throws(
    changed(field('Package: canaveral-console', 'Package: other')),
    /would not replace an earlier one/,
  );
  assert.deepEqual(changed(() => {})(), BUILD);
});
