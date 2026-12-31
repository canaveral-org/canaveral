#!/usr/bin/env node
/**
 * Builds the Console for a browser: the page that canaverald carries and
 * serves. `CANAVERAL_CONSOLE_WEB=<output>` compiles it into the daemon.
 */
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { createServer } from 'node:net';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { gzipSync, inflateSync } from 'node:zlib';

import { ASSETS, CONSOLE, EXECUTABLE, notices } from './console-app.mjs';
import { FILES } from './console-page.mjs';
import { ROOT } from './package.mjs';

const TRIPLE = 'wasm32-unknown-unknown';
export const WEB = join(CONSOLE, 'web');

const USAGE = `Usage: node tools/release/console-web.mjs build --output <new directory>
       node tools/release/console-web.mjs check --daemon <canaverald> --browser <Chrome or Chromium>`;

/** The TrueType font in a WOFF 1.0 file: the same tables, each packed by itself. */
export function unpackFont(woff) {
  if (woff.toString('latin1', 0, 4) !== 'wOFF') {
    throw new Error('This is not a WOFF 1.0 font.');
  }
  const count = woff.readUInt16BE(12);
  const power = Math.floor(Math.log2(count));
  const head = Buffer.alloc(12 + 16 * count);
  const tables = [];
  woff.copy(head, 0, 4, 8);
  const search = [count, 16 << power, power, 16 * count - (16 << power)];
  for (const [index, value] of search.entries()) {
    head.writeUInt16BE(value, 4 + 2 * index);
  }
  let at = head.length;
  // The tables keep the order of the original, which the font's checksum covers.
  const entries = Array.from({ length: count }, (_, index) => {
    const [offset, packed, length] = [4, 8, 12].map((field) =>
      woff.readUInt32BE(44 + 20 * index + field),
    );
    return { entry: 44 + 20 * index, record: 12 + 16 * index, offset, packed, length };
  }).toSorted((one, other) => one.offset - other.offset);
  for (const { entry, record, offset, packed, length } of entries) {
    const bytes = woff.subarray(offset, offset + packed);
    const table = packed < length ? inflateSync(bytes) : bytes;
    if (table.length !== length) {
      throw new Error('A table of the font has another length than it says.');
    }
    woff.copy(head, record, entry, entry + 4);
    woff.copy(head, record + 4, entry + 16, entry + 20);
    head.writeUInt32BE(at, record + 8);
    head.writeUInt32BE(length, record + 12);
    const padded = Buffer.alloc((length + 3) & ~3);
    table.copy(padded);
    tables.push(padded);
    at += padded.length;
  }
  return Buffer.concat([head, ...tables]);
}

/** The version of `name` that the Console is locked to. */
export function lockedVersion(name, lock = readFileSync(join(CONSOLE, 'Cargo.lock'), 'utf8')) {
  const version = new RegExp(`^name = "${name}"\\nversion = "([^"]+)"$`, 'm').exec(lock)?.[1];
  if (!version) {
    throw new Error(`The Console's Cargo.lock has no ${name}.`);
  }
  return version;
}

function checkTool() {
  const version = lockedVersion('wasm-bindgen');
  let found;
  try {
    found = execFileSync('wasm-bindgen', ['--version'], { encoding: 'utf8' }).trim();
  } catch {
    found = 'none';
  }
  if (found !== `wasm-bindgen ${version}`) {
    throw new Error(
      `This needs wasm-bindgen ${version} and found ${found}. Run: cargo install --locked wasm-bindgen-cli --version ${version}`,
    );
  }
}

/** Compiles the Console and writes `console.js` and `console_bg.wasm` to `directory`. */
function compile(directory) {
  checkTool();
  const cargoHome = process.env.CARGO_HOME ?? join(homedir(), '.cargo');
  const output = resolve(process.env.CARGO_TARGET_DIR ?? join(CONSOLE, 'target'));
  execFileSync(
    'cargo',
    ['build', '--release', '--locked', '--bin', EXECUTABLE, '--target', TRIPLE],
    {
      cwd: CONSOLE,
      stdio: 'inherit',
      env: {
        ...process.env,
        // A person waits for every byte, unlike for those of the app.
        CARGO_PROFILE_RELEASE_OPT_LEVEL: 's',
        CARGO_PROFILE_RELEASE_LTO: 'fat',
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS: '1',
        CARGO_ENCODED_RUSTFLAGS: [
          `--remap-path-prefix=${cargoHome}=/cargo`,
          `--remap-path-prefix=${ROOT}=/canaveral`,
          `--remap-path-prefix=${output}=/target`,
        ].join('\x1f'),
      },
    },
  );
  execFileSync(
    'wasm-bindgen',
    [
      '--target',
      'web',
      '--no-typescript',
      '--out-name',
      'console',
      '--out-dir',
      directory,
      join(output, TRIPLE, 'release', `${EXECUTABLE}.wasm`),
    ],
    { stdio: 'inherit' },
  );
}

/** Everything of the page but what Cargo makes. */
function sources() {
  const web = (name) => readFileSync(join(WEB, name));
  const fonts = readdirSync(join(WEB, 'fonts')).filter((name) => name.endsWith('.woff'));
  const { LICENSE, ...others } = notices(TRIPLE);
  return {
    ...others,
    ...Object.fromEntries(
      fonts.map((name) => [name.replace(/woff$/, 'ttf'), unpackFont(web(`fonts/${name}`))]),
    ),
    'LICENSE.txt': LICENSE,
    'PLEX_LICENSE.txt': web('fonts/LICENSE.txt'),
    'icon.svg': readFileSync(join(ASSETS, 'icon.svg')),
    'start.js': web('start.js'),
    'style.css': web('style.css'),
  };
}

/**
 * Writes the page, packed with gzip. The files are in a folder named after
 * what is in them, so a browser can keep them for good and never mixes two
 * versions.
 */
export function assemble(directory, files, index = readFileSync(join(WEB, 'index.html'), 'utf8')) {
  const names = Object.keys(files).toSorted();
  if (names.join() !== FILES.join()) {
    throw new Error(`The page has ${names.join(', ')}, and not ${FILES.join(', ')}.`);
  }
  const hash = createHash('sha256');
  for (const name of names) {
    hash.update(`${name} ${files[name].length}\n`).update(files[name]);
  }
  const assets = `assets/${hash.digest('hex').slice(0, 16)}`;
  mkdirSync(join(directory, assets), { recursive: true });
  const write = (name, bytes) => {
    const packed = gzipSync(bytes, { level: 9 });
    // Which system packed it makes no difference to anyone.
    packed[9] = 255;
    writeFileSync(join(directory, `${name}.gz`), packed);
    return packed.length;
  };
  let size = write('index.html', Buffer.from(index.replaceAll('{{assets}}', `/${assets}`)));
  for (const name of names) {
    size += write(`${assets}/${name}`, files[name]);
  }
  return { assets, size };
}

function build(args) {
  const {
    values: { output },
  } = parseArgs({ args, options: { output: { type: 'string' } } });
  if (!output) {
    throw new Error(USAGE);
  }
  const directory = resolve(output);
  const work = mkdtempSync(join(tmpdir(), 'canaveral-console-web-'));
  mkdirSync(directory);
  try {
    compile(work);
    const made = Object.fromEntries(
      ['console.js', 'console_bg.wasm'].map((name) => [name, readFileSync(join(work, name))]),
    );
    const { assets, size } = assemble(directory, { ...sources(), ...made });
    console.log(
      `${directory}: ${assets}, ${(size / 1e6).toFixed(2)} MB packed, ${(made['console_bg.wasm'].length / 1e6).toFixed(2)} MB of WebAssembly`,
    );
  } finally {
    rmSync(work, { recursive: true });
  }
}

/** Whether a page that a browser wrote out shows the Console: it is drawn, and no notice covers it. */
export function isOpen(page) {
  return /<canvas[ >]/.test(page) && /<div id="notice"[^>]* hidden=""/.test(page);
}

async function freePort() {
  const server = createServer().listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();
  server.close();
  await once(server, 'close');
  return port;
}

/**
 * Opens `address` in a browser that has no display or graphics card, and returns the page once it shows the
 * Console. The graphics start in their own time, so the clock of the page has to be the real one.
 */
async function openPage(browser, address, profile) {
  const flags = [
    '--headless',
    '--no-first-run',
    '--use-angle=swiftshader',
    '--enable-unsafe-swiftshader',
    '--remote-debugging-port=0',
    `--user-data-dir=${profile}`,
  ];
  const child = spawn(browser, [...flags, address], { stdio: 'ignore' });
  const ended = once(child, 'exit');
  let socket;
  let page = '';
  try {
    for (const end = Date.now() + 60_000; Date.now() < end && !isOpen(page); await sleep(500)) {
      if (child.exitCode !== null) {
        throw new Error(`The browser ended with status ${child.exitCode}.`);
      }
      const opened = join(profile, 'DevToolsActivePort');
      if (!socket && existsSync(opened)) {
        const tabs = await fetch(
          `http://127.0.0.1:${readFileSync(opened, 'utf8').split('\n')[0]}/json/list`,
        ).then((response) => response.json());
        const tab = tabs.find(({ url }) => url === address);
        if (!tab) {
          continue;
        }
        socket = new WebSocket(tab.webSocketDebuggerUrl);
        socket.addEventListener('message', ({ data }) => {
          page = JSON.parse(data).result?.result?.value ?? page;
        });
        await once(socket, 'open');
      }
      socket?.send(
        JSON.stringify({
          id: 1,
          method: 'Runtime.evaluate',
          params: { expression: 'document.documentElement.outerHTML' },
        }),
      );
    }
    return page;
  } finally {
    socket?.close();
    child.kill();
    await ended;
  }
}

/** Starts a disposable daemon and opens its page. */
async function check(args) {
  const {
    values: { daemon, browser },
  } = parseArgs({ args, options: { daemon: { type: 'string' }, browser: { type: 'string' } } });
  if (!daemon || !browser) {
    throw new Error(USAGE);
  }
  // The daemon keeps a socket in here, and the path of a socket has to be short.
  const work = mkdtempSync('/tmp/canaveral-page-');
  const address = `http://127.0.0.1:${await freePort()}/`;
  writeFileSync(join(work, 'config.json'), '{}');
  const options = [
    `--bind=${new URL(address).host}`,
    '--config=config.json',
    '--state-dir=state',
    '--runtime-dir=run',
    '--control=true',
    '--host=false',
  ];
  const child = spawn(resolve(daemon), ['serve', ...options], { cwd: work, stdio: 'ignore' });
  const ended = once(child, 'exit');
  try {
    let status = 'nothing';
    for (let attempt = 0; attempt < 60 && status !== 200 && child.exitCode === null; attempt++) {
      await sleep(500);
      status = await fetch(address).then(
        (response) => response.status,
        () => status,
      );
    }
    if (status !== 200) {
      throw new Error(`${address} answered ${status}, not 200.`);
    }
    const page = await openPage(browser, address, join(work, 'browser'));
    if (!isOpen(page)) {
      throw new Error(`The Console did not open. The page was:\n${page}`);
    }
    console.log('The Console opens in the browser.');
  } finally {
    child.kill();
    await ended;
    rmSync(work, { recursive: true, force: true, maxRetries: 5 });
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const [command, ...args] = process.argv.slice(2);
  try {
    if (command === 'build') {
      build(args);
    } else if (command === 'check') {
      await check(args);
    } else {
      throw new Error(USAGE);
    }
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
