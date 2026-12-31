/** The bundle itself, with the real codesign, iconutil, plutil and ditto. The core/console-app suite runs it on macOS. */
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import {
  appendFileSync,
  cpSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { APP, ENTITLEMENTS, assemble, checkApp, versionLine, zipApp } from './console-app.mjs';

const mac = process.platform !== 'darwin' && 'building an app bundle needs macOS';
const BUILD = { version: '1.2.3', build: 45, commit: 'a'.repeat(40) };
const RESOURCES = {
  LICENSE: 'licence',
  'RUST_STD_NOTICES.html': 'std',
  'THIRD_PARTY_LICENSES.txt': 'packages',
  'THIRD_PARTY_NOTICES.md': 'notices',
};
const temporary = (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-console-app-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
};

/** A real program for `minimum` that answers `--version` as the Console does. */
function program(
  directory,
  { minimum = '15.0', arch = 'arm64', prints = versionLine(BUILD), library } = {},
) {
  const source = join(directory, 'program.c');
  const output = join(directory, 'program');
  writeFileSync(
    source,
    `#include <stdio.h>\nint main(void) { fputs(${JSON.stringify(prints)}, stdout); return 0; }\n`,
  );
  const clang = (...args) =>
    execFileSync('xcrun', ['clang', '-arch', arch, `-mmacosx-version-min=${minimum}`, ...args]);
  const linked = library ? [join(directory, 'library.dylib')] : [];
  if (library) {
    writeFileSync(join(directory, 'library.c'), 'int other(void) { return 0; }\n');
    clang('-dynamiclib', '-install_name', library, '-o', linked[0], join(directory, 'library.c'));
  }
  clang('-o', output, source, ...linked);
  return output;
}
const build = (directory, options) =>
  assemble({ directory, binary: program(directory, options), build: BUILD, resources: RESOURCES });
const resign = (app, ...args) =>
  execFileSync('codesign', ['--force', ...args, '--sign', '-', app], { stdio: 'pipe' });

test('a bundle is complete, signed with the hardened runtime and runs', { skip: mac }, (t) => {
  const directory = temporary(t);
  const app = build(directory);
  assert.deepEqual(checkApp(app), BUILD);
  assert.throws(
    () => checkApp(app, { signature: 'developer-id' }),
    /signature is adhoc, not developer-id/,
  );

  // What comes out of the archive is the same app.
  const archive = zipApp(app, directory, BUILD);
  const unpacked = join(directory, 'unpacked');
  assert.match(archive, /canaveral-console-1\.2\.3-45-macos-arm64\.zip$/);
  execFileSync('ditto', ['-x', '-k', archive, unpacked]);
  assert.deepEqual(checkApp(join(unpacked, APP)), BUILD);
});

test('a bundle that would not run on a supported Mac is refused', { skip: mac }, (t) => {
  assert.throws(() => checkApp(build(temporary(t), { minimum: '26.0' })), /needs macOS 26\.0/);
  assert.throws(
    () => checkApp(build(temporary(t), { arch: 'x86_64' })),
    /not an executable for macos-arm64/,
  );
  assert.throws(
    () => checkApp(build(temporary(t), { library: '/opt/example/lib/other.dylib' })),
    /libraries that macOS does not have: \/opt\/example\/lib\/other\.dylib/,
  );
  assert.throws(
    () => checkApp(build(temporary(t), { prints: versionLine({ ...BUILD, build: 44 }) })),
    /The app reports .*build 44/,
  );
  assert.throws(
    () =>
      checkApp(build(temporary(t), { prints: `${versionLine(BUILD)}/Users/builder/src` }), {
        privatePaths: ['/Users/builder'],
      }),
    /path of the build machine/,
  );
});

test('a bundle can be checked without running anything of it', { skip: mac }, (t) => {
  const app = build(temporary(t), { prints: 'something else' });
  assert.throws(() => checkApp(app), /The app reports "something else"/);
  assert.deepEqual(checkApp(app, { run: false }), BUILD);
});

test('a changed bundle is refused', { skip: mac }, (t) => {
  const directory = temporary(t);
  const original = build(directory);
  const changed = (change) => {
    const app = join(mkdtempSync(join(directory, 'changed-')), APP);
    cpSync(original, app, { recursive: true });
    change(app);
    return () => checkApp(app);
  };
  const plist = (key, value) => (app) => {
    execFileSync('plutil', ['-replace', key, '-string', value, join(app, 'Contents/Info.plist')]);
    resign(app, '--options', 'runtime', '--entitlements', ENTITLEMENTS);
  };
  assert.throws(
    changed((app) => appendFileSync(join(app, 'Contents/Resources/LICENSE'), 'more')),
    /codesign --verify/,
  );
  assert.throws(
    changed((app) => rmSync(join(app, 'Contents/Resources/AppIcon.icns'))),
    /misses Contents\/Resources\/AppIcon\.icns/,
  );
  assert.throws(
    changed((app) => writeFileSync(join(app, 'Contents/MacOS/other'), '')),
    /unexpected files: Contents\/MacOS\/other/,
  );
  assert.throws(
    changed((app) => symlinkSync('/etc/hosts', join(app, 'Contents/Resources/link'))),
    /not a regular file/,
  );
  assert.throws(
    changed(plist('CFBundleIdentifier', 'com.example.other')),
    /for CFBundleIdentifier/,
  );
  assert.throws(changed(plist('LSMinimumSystemVersion', '14.0')), /for LSMinimumSystemVersion/);
  assert.throws(changed(plist('LSUIElement', 'true')), /for LSUIElement/);
  assert.throws(
    changed((app) => resign(app)),
    /without the hardened runtime/,
  );
  assert.throws(
    changed((app) => resign(app, '--options', 'runtime', '--identifier', 'com.example.other')),
    /not signed as com\.canaveral\.console/,
  );
  assert.throws(
    changed((app) => {
      const debug = join(directory, 'debug.plist');
      writeFileSync(
        debug,
        readFileSync(ENTITLEMENTS, 'utf8').replace(
          '<dict/>',
          '<dict><key>com.apple.security.get-task-allow</key><true/></dict>',
        ),
      );
      resign(app, '--options', 'runtime', '--entitlements', debug);
    }),
    /entitlements it does not need: com\.apple\.security\.get-task-allow/,
  );
  assert.deepEqual(changed(() => {})(), BUILD);
});
