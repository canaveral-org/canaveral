import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { closure, neededBy, readIndex } from './update-vm-engine.mjs';

const index = readIndex(`Package: qemu
Depends: libc6 (>= 2.41), libaio1t64 | libaio1, seabios
Pre-Depends: loader

Package: libc6
Provides: loader, libc6-virtual (= 1)

Package: libaio1t64
Depends: libc6

Package: libaio1

Package: seabios
Description: firmware
 Depends: nothing at all
`);

test('a set has every package that QEMU needs, once', () => {
  assert.deepEqual(closure(index, ['qemu']).map(item => item.Package).sort(), ['libaio1t64', 'libc6', 'qemu', 'seabios']);
});

test('a package is found by what it provides', () => {
  assert.equal(index.get('loader').Package, 'libc6');
});

/** An ELF file with a dynamic section that asks for these libraries. */
function elf(names) {
  const strings = Buffer.from(`\0${names.join('\0')}\0`, 'latin1');
  const file = Buffer.alloc(0x300);
  file.writeUInt32BE(0x7f454c46, 0);
  file.set([2, 1], 4);
  file.writeBigUInt64LE(64n, 32);
  file.writeUInt16LE(56, 54);
  file.writeUInt16LE(2, 56);
  const segment = (start, type, offset, address, size) => {
    file.writeUInt32LE(type, start);
    [offset, address, size].forEach((value, place) => file.writeBigUInt64LE(BigInt(value), start + [8, 16, 32][place]));
  };
  segment(64, 1, 0x100, 0x1100, 0x200);
  const entries = [...names.map(name => [1, strings.indexOf(name)]), [5, 0x1200], [0, 0]];
  segment(120, 2, 0x100, 0x1100, entries.length * 16);
  entries.flat().forEach((value, place) => file.writeBigUInt64LE(BigInt(value), 0x100 + place * 8));
  file.set(strings, 0x200);
  return file;
}

test('the libraries of a program are read from it', () => {
  assert.deepEqual(neededBy(elf(['libc.so.6', 'libz.so.1'])), ['libc.so.6', 'libz.so.1']);
  assert.throws(() => neededBy(Buffer.alloc(64)), /not a 64-bit ELF file/);
});

test('the pins name one package and one checksum for every file', () => {
  const pins = JSON.parse(readFileSync(new URL('../../src/apps/daemon/src/compute/engine-pins.json', import.meta.url), 'utf8'));
  for (const name of ['x86_64', 'aarch64']) {
    for (const item of pins[name].packages) {
      assert.match(item.sha256, /^[0-9a-f]{64}$/);
      assert.ok(item.path.startsWith('pool/main/') && item.path.endsWith('.deb') && item.bytes > 0);
      for (const file of item.files) assert.match(file.sha256, /^[0-9a-f]{64}$/);
    }
  }
});
