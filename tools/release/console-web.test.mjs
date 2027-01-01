import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { gunzipSync } from 'node:zlib';

import { FILES, checkCarried, fontsOf, readPage } from './console-page.mjs';
import { WEB, assemble, isOpen, lockedVersion, unpackFont } from './console-web.mjs';
import { ROOT } from './package.mjs';
import { pageFiles } from './test-data.mjs';

const page = (change) => ({ ...pageFiles(), ...(change && { [change]: Buffer.from('changed') }) });
const temporary = (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-console-web-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
};

/** The sum of 32-bit words that TrueType uses, over whole tables. */
const sum = (bytes) => {
  let total = 0;
  for (let at = 0; at < bytes.length; at += 4) {
    total = (total + bytes.readUInt32BE(at)) >>> 0;
  }
  return total;
};

test('the fonts of the browser Console unpack to whole TrueType fonts', () => {
  const fonts = readdirSync(join(WEB, 'fonts')).filter((name) => name.endsWith('.woff'));
  assert.deepEqual(
    fonts.map((name) => name.replace(/woff$/, 'ttf')).toSorted(),
    FILES.filter((name) => name.endsWith('.ttf')),
  );
  for (const name of fonts) {
    const font = unpackFont(readFileSync(join(WEB, 'fonts', name)));
    assert.equal(font.readUInt32BE(0), 0x00010000, name);
    // A font says what makes the sum of all of it this number.
    assert.equal(sum(font), 0xb1b0afba, name);
    for (let index = 0; index < font.readUInt16BE(4); index++) {
      const [offset, length] = [8, 12].map((field) => font.readUInt32BE(12 + 16 * index + field));
      assert.ok(offset % 4 === 0 && offset + length <= font.length, name);
    }
  }
  assert.throws(() => unpackFont(Buffer.from('OTTO')), /not a WOFF/);
});

/** Whether the font draws a character of the first Unicode plane, by its table of format 4. */
function draws(font, code) {
  const tables = Array.from({ length: font.readUInt16BE(4) }, (_, index) => 12 + 16 * index);
  const cmap = font.readUInt32BE(
    tables.find((at) => font.toString('latin1', at, at + 4) === 'cmap') + 8,
  );
  const at = Array.from(
    { length: font.readUInt16BE(cmap + 2) },
    (_, index) => cmap + font.readUInt32BE(cmap + 8 + 8 * index),
  ).find((entry) => font.readUInt16BE(entry) === 4);
  const twice = font.readUInt16BE(at + 6);
  const field = (list, index) => at + 14 + list * twice + (list ? 2 : 0) + 2 * index;
  for (let index = 0; index < twice / 2; index++) {
    if (font.readUInt16BE(field(0, index)) < code) {
      continue;
    }
    const start = font.readUInt16BE(field(1, index));
    if (start > code) {
      return false;
    }
    const range = font.readUInt16BE(field(3, index));
    const delta = font.readUInt16BE(field(2, index));
    const glyph = range ? font.readUInt16BE(field(3, index) + range + 2 * (code - start)) : code;
    return Boolean(glyph && (glyph + delta) & 0xffff);
  }
  return false;
}

test('the fonts of the browser Console have every sign in its texts', () => {
  const source = join(WEB, '../src');
  const texts = readdirSync(source, { recursive: true }).filter(
    (name) => /(^|\/)text(\.rs$|\/)/.test(name) && name.endsWith('.rs'),
  );
  assert.ok(texts.length > 10);
  // The desktop app alone shows this one.
  const signs = new Set(
    texts
      .flatMap((name) => [
        ...readFileSync(join(source, name), 'utf8').replace(/^pub const FIND_MAC: .*$/m, ''),
      ])
      .filter((sign) => sign > '~'),
  );
  assert.ok(signs.has('…'));
  for (const name of readdirSync(join(WEB, 'fonts')).filter((name) => name.endsWith('.woff'))) {
    const font = unpackFont(readFileSync(join(WEB, 'fonts', name)));
    assert.ok(draws(font, 'K'.codePointAt(0)) && !draws(font, '⌘'.codePointAt(0)), name);
    assert.deepEqual(
      [...signs].filter((sign) => !draws(font, sign.codePointAt(0))),
      [],
      name,
    );
  }
});

test('the browser Console keeps its files in a folder named after them', (t) => {
  const root = temporary(t);
  const index = '<script src="{{assets}}/start.js"></script><link href="{{assets}}/style.css">';
  const read = (directory, name) =>
    gunzipSync(readFileSync(join(root, directory, `${name}.gz`))).toString();
  const first = assemble(join(root, 'first'), page(), index);
  assert.match(first.assets, /^assets\/[0-9a-f]{16}$/);
  assert.equal(
    read('first', 'index.html'),
    `<script src="/${first.assets}/start.js"></script><link href="/${first.assets}/style.css">`,
  );
  assert.deepEqual(
    readdirSync(join(root, 'first', first.assets)).toSorted(),
    FILES.map((name) => `${name}.gz`).toSorted(),
  );
  for (const [name, bytes] of Object.entries(page())) {
    assert.equal(read('first', `${first.assets}/${name}`), bytes.toString());
  }
  assert.equal(assemble(join(root, 'again'), page(), index).assets, first.assets);
  assert.notEqual(assemble(join(root, 'other'), page('start.js'), index).assets, first.assets);

  const incomplete = page();
  delete incomplete['console.js'];
  assert.throws(() => assemble(join(root, 'bad'), incomplete, index), /The page has/);
});

test('a daemon carries the whole browser Console or is refused', (t) => {
  const root = temporary(t);
  const directory = join(root, 'page');
  const { assets } = assemble(directory, page(), 'index');
  const read = readPage(directory);
  const binary = Buffer.concat([Buffer.from('start'), ...read.values(), Buffer.from('end')]);
  assert.deepEqual([...read.keys()], [...FILES, 'index.html']);
  checkCarried(binary, read, 'linux-x86_64');
  assert.throws(
    () => checkCarried(Buffer.from('an API only'), read, 'linux-x86_64'),
    /linux-x86_64 canaverald does not carry IBMPlexMono-Regular\.ttf/,
  );
  const other = Buffer.from(binary);
  other[binary.indexOf(read.get('console_bg.wasm')) + 12] ^= 1;
  assert.throws(() => checkCarried(other, read, 'macos-arm64'), /does not carry console_bg\.wasm/);
  assert.deepEqual(
    [...fontsOf(read)].map(([name, bytes]) => [name, bytes.toString()]),
    FILES.filter((name) => name.endsWith('.ttf')).map((name) => [name, name]),
  );

  writeFileSync(join(directory, 'other.gz'), '');
  assert.throws(() => readPage(directory), /no whole page of the Console/);
  rmSync(join(directory, 'other.gz'));
  rmSync(join(directory, assets, 'console_bg.wasm.gz'));
  assert.throws(() => readPage(directory), /no whole page of the Console/);
  assemble(join(root, 'broken'), page('console_bg.wasm'), 'index');
  assert.throws(() => readPage(join(root, 'broken')), /no browser can run/);
  // The build script of the daemon knows the same files.
  const script = readFileSync(join(ROOT, 'src/apps/daemon/build.rs'), 'utf8');
  const known = /const ASSETS: \[&str; \d+\] = \[([^\]]*)\]/.exec(script)[1];
  assert.deepEqual(
    [...known.matchAll(/"([^"]+)"/g)].map((match) => match[1]),
    FILES,
  );
});

test('the page of the browser Console runs nothing of its own inline', () => {
  const index = readFileSync(join(WEB, 'index.html'), 'utf8');
  // The daemon forbids it, so such a page would not start.
  assert.doesNotMatch(index, /<style|\sstyle=|\son[a-z]+=|<script(?![^>]*\ssrc=)/);
  assert.match(index, /<script type="module" src="\{\{assets\}\}\/start\.js">/);
  for (const [, name] of index.matchAll(/\{\{assets\}\}\/([^"]+)"/g)) {
    assert.ok(FILES.includes(name), name);
  }
});

test('the browser Console counts as open once it is drawn and nothing covers it', () => {
  const index = readFileSync(join(WEB, 'index.html'), 'utf8');
  const canvas = '<canvas tabindex="0"></canvas>';
  assert.equal(isOpen(index), false);
  assert.equal(isOpen(index + canvas), false);
  assert.equal(isOpen(index.replace('role="status"', 'role="status" hidden=""')), false);
  assert.equal(isOpen(index.replace('role="status"', 'role="status" hidden=""') + canvas), true);
});

test('the browser Console is bound with the version it is locked to', () => {
  assert.match(lockedVersion('wasm-bindgen'), /^\d+\.\d+\.\d+$/);
  assert.equal(
    lockedVersion('b', 'name = "a"\nversion = "1.0.0"\n\nname = "b"\nversion = "2.0.0"\n'),
    '2.0.0',
  );
  assert.throws(() => lockedVersion('missing', ''), /has no missing/);
});
