import assert from 'node:assert/strict';
import test from 'node:test';

import { checksumOf, idOf, merge, newestBuild } from './update-system-images.mjs';

const digest = 'ab'.repeat(32);

test('reads the checksum of exactly one file', () => {
  const sums = `${digest} *disk.img\n${'cd'.repeat(32)} *disk.img.old\n`;
  assert.equal(checksumOf(sums, 'disk.img', 'sha256'), `sha256:${digest}`);
  assert.throws(() => checksumOf(sums, 'other.img', 'sha256'));
  assert.throws(() => checksumOf(sums, 'disk.img', 'sha512'));
  assert.throws(() => checksumOf(sums + sums, 'disk.img', 'sha256'));
  const named = `# disk.img: 12 bytes\nSHA256 (disk.img) = ${digest}\n`;
  assert.equal(checksumOf(named, 'disk.img', 'sha256'), `sha256:${digest}`);
  assert.throws(() => checksumOf(named, 'disk.img', 'sha512'));
});

test('takes the newest build by its numbers', () => {
  assert.equal(newestBuild(['45-1.10', '45-1.4', '45-1.9']), '45-1.10');
  assert.equal(newestBuild(['20261213', '20261213.1', '20261212']), '20261213.1');
  assert.equal(newestBuild(['20261217-999', '20261217-2695']), '20261217-2695');
  assert.equal(newestBuild([]), undefined);
});

test('makes the same valid UUID from the same checksum', () => {
  assert.equal(idOf(`sha256:${digest}`), 'abababab-abab-8bab-abab-abababababab');
});

test('keeps older builds, because machines refer to them', () => {
  const image = (id, version, build) => ({
    id,
    system: 'debian',
    version,
    architecture: 'x86_64',
    build,
    superseded: false,
  });
  const list = [image('old', '13', '1'), image('else', '12', '1')];
  const next = merge(list, [image('new', '13', '2')]);
  assert.deepEqual(
    next.map(({ id, superseded }) => [id, superseded]),
    [
      ['new', false],
      ['old', true],
      ['else', false],
    ],
  );
  assert.deepEqual(merge(next, [image('new', '13', '2')]), next);
});
