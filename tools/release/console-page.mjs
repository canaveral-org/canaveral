/** What the page of the Console for a browser consists of, and how canaverald carries it. */
import { readFileSync, readdirSync } from 'node:fs';
import { join, sep } from 'node:path';
import { gunzipSync } from 'node:zlib';

import { STD_NOTICES } from './assets.mjs';

/** Its files beside `index.html`. The build script of canaverald accepts no others. */
export const FILES = [
  'IBMPlexMono-Regular.ttf',
  'IBMPlexSans-Medium.ttf',
  'IBMPlexSans-Regular.ttf',
  'IBMPlexSans-SemiBold.ttf',
  'LICENSE.txt',
  'PLEX_LICENSE.txt',
  STD_NOTICES,
  'THIRD_PARTY_LICENSES.txt',
  'THIRD_PARTY_NOTICES.md',
  'console.js',
  'console_bg.wasm',
  'icon.svg',
  'start.js',
  'style.css',
].toSorted();

/** Reads the page in `directory` as name to packed bytes, and refuses one that is not whole. */
export function readPage(directory) {
  const paths = readdirSync(directory, { recursive: true, withFileTypes: true })
    .filter((entry) => !entry.isDirectory())
    .map((entry) =>
      join(entry.parentPath, entry.name).slice(join(directory, sep).length).split(sep).join('/'),
    )
    .toSorted();
  const assets = /^assets\/[0-9a-f]{16}\//.exec(paths[0])?.[0];
  const names = [...FILES.map((name) => `${assets}${name}.gz`), 'index.html.gz'];
  if (paths.join() !== names.join()) {
    throw new Error(
      `${directory} has no whole page of the Console: ${paths.join(', ') || 'nothing'}.`,
    );
  }
  const page = new Map(
    [...FILES, 'index.html'].map((name, index) => [
      name,
      readFileSync(join(directory, names[index])),
    ]),
  );
  if (!WebAssembly.validate(gunzipSync(page.get('console_bg.wasm')))) {
    throw new Error(`${directory} has a Console that no browser can run.`);
  }
  return page;
}

/** Refuses a canaverald that does not carry every file of `page`. */
export function checkCarried(binary, page, target) {
  for (const [name, packed] of page) {
    if (!binary.includes(packed)) {
      throw new Error(`The ${target} canaverald does not carry ${name} of the Console.`);
    }
  }
}

/** The fonts of the page, as name to bytes. */
export const fontsOf = (page) =>
  new Map(
    [...page]
      .filter(([name]) => name.endsWith('.ttf'))
      .map(([name, packed]) => [name, gunzipSync(packed)]),
  );
