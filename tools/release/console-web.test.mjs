import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { gunzipSync } from 'node:zlib';
import { FILES, WEB, assemble, isOpen, lockedVersion, unpackFont } from './console-web.mjs';

const page = change => Object.fromEntries(FILES.map(name => [name, Buffer.from(name === change ? 'changed' : name)]));
const temporary = t => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-console-web-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
};

/** The sum of 32-bit words that TrueType uses, over whole tables. */
const sum = bytes => {
  let total = 0;
  for (let at = 0; at < bytes.length; at += 4) total = (total + bytes.readUInt32BE(at)) >>> 0;
  return total;
};

test('the fonts of the browser Console unpack to whole TrueType fonts', () => {
  const fonts = readdirSync(join(WEB, 'fonts')).filter(name => name.endsWith('.woff'));
  assert.deepEqual(fonts.map(name => name.replace(/woff$/, 'ttf')).sort(), FILES.filter(name => name.endsWith('.ttf')));
  for (const name of fonts) {
    const font = unpackFont(readFileSync(join(WEB, 'fonts', name)));
    assert.equal(font.readUInt32BE(0), 0x00010000, name);
    // A font says what makes the sum of all of it this number.
    assert.equal(sum(font), 0xb1b0afba, name);
    for (let index = 0; index < font.readUInt16BE(4); index++) {
      const [offset, length] = [8, 12].map(field => font.readUInt32BE(12 + 16 * index + field));
      assert.ok(offset % 4 === 0 && offset + length <= font.length, name);
    }
  }
  assert.throws(() => unpackFont(Buffer.from('OTTO')), /not a WOFF/);
});

test('the browser Console keeps its files in a folder named after them', t => {
  const root = temporary(t), index = '<script src="{{assets}}/start.js"></script><link href="{{assets}}/style.css">';
  const read = (directory, name) => gunzipSync(readFileSync(join(root, directory, `${name}.gz`))).toString();
  const first = assemble(join(root, 'first'), page(), index);
  assert.match(first.assets, /^assets\/[0-9a-f]{16}$/);
  assert.equal(read('first', 'index.html'), `<script src="/${first.assets}/start.js"></script><link href="/${first.assets}/style.css">`);
  assert.deepEqual(readdirSync(join(root, 'first', first.assets)).sort(), FILES.map(name => `${name}.gz`).sort());
  for (const name of FILES) assert.equal(read('first', `${first.assets}/${name}`), name);
  assert.equal(assemble(join(root, 'again'), page(), index).assets, first.assets);
  assert.notEqual(assemble(join(root, 'other'), page('start.js'), index).assets, first.assets);

  const { 'console.js': _, ...incomplete } = page();
  assert.throws(() => assemble(join(root, 'bad'), incomplete, index), /The page has/);
});

test('the page of the browser Console runs nothing of its own inline', () => {
  const index = readFileSync(join(WEB, 'index.html'), 'utf8');
  // The daemon forbids it, so such a page would not start.
  assert.doesNotMatch(index, /<style|\sstyle=|\son[a-z]+=|<script(?![^>]*\ssrc=)/);
  assert.match(index, /<script type="module" src="\{\{assets\}\}\/start\.js">/);
  for (const [, name] of index.matchAll(/\{\{assets\}\}\/([^"]+)"/g)) assert.ok(FILES.includes(name), name);
});

test('the browser Console counts as open once it is drawn and nothing covers it', () => {
  const index = readFileSync(join(WEB, 'index.html'), 'utf8'), canvas = '<canvas tabindex="0"></canvas>';
  assert.equal(isOpen(index), false);
  assert.equal(isOpen(index + canvas), false);
  assert.equal(isOpen(index.replace('role="status"', 'role="status" hidden=""')), false);
  assert.equal(isOpen(index.replace('role="status"', 'role="status" hidden=""') + canvas), true);
});

test('the browser Console is bound with the version it is locked to', () => {
  assert.match(lockedVersion('wasm-bindgen'), /^\d+\.\d+\.\d+$/);
  assert.equal(lockedVersion('b', 'name = "a"\nversion = "1.0.0"\n\nname = "b"\nversion = "2.0.0"\n'), '2.0.0');
  assert.throws(() => lockedVersion('missing', ''), /has no missing/);
});
