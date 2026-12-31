#!/usr/bin/env node
// Rewrites the pins of the QEMU that Linux hosts run virtual machines with,
// from Debian's packages. Run it, read the diff and open a pull request:
//
//   node tools/build/update-vm-engine.mjs
//
// QEMU publishes no programs of its own. The set holds QEMU, the libraries it
// loads and the firmware, so it runs on any distribution and leaves the
// host's own QEMU alone. Every package comes from a dated archive that keeps
// its files, by the checksum of the archive's index.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  lstatSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  readlinkSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join, posix, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PINS = resolve(
  fileURLToPath(import.meta.url),
  '../../../src/apps/daemon/src/compute/engine-pins.json',
);
const SUITE = 'trixie';
const targets = [
  {
    architecture: 'x86_64',
    debian: 'amd64',
    triplet: 'x86_64-linux-gnu',
    program: 'qemu-system-x86_64',
    roots: ['qemu-system-x86', 'ovmf', 'ipxe-qemu'],
    modules: [],
    share: ['seabios/vgabios-stdvga.bin', 'qemu/kvmvapic.bin'],
    firmware: ['OVMF/OVMF_CODE_4M.fd', 'OVMF/OVMF_VARS_4M.fd'],
  },
  {
    architecture: 'aarch64',
    debian: 'arm64',
    triplet: 'aarch64-linux-gnu',
    program: 'qemu-system-aarch64',
    roots: ['qemu-system-arm', 'qemu-efi-aarch64', 'ipxe-qemu'],
    modules: ['hw-display-virtio-gpu', 'hw-display-virtio-gpu-pci'],
    share: [],
    firmware: ['AAVMF/AAVMF_CODE.no-secboot.fd', 'AAVMF/AAVMF_VARS.fd'],
  },
];
// The packages with the modules of QEMU, of which the set needs few.
const MODULES = /^qemu-(?:block-extra|system-(?:common|gui|modules-.+))$/;

/** The packages of an index, by name and by what they provide. */
export function readIndex(text) {
  const packages = new Map();
  for (const part of text.split('\n\n')) {
    const fields = Object.fromEntries(
      part
        .split('\n')
        .map((line) => /^([\w-]+): (.*)$/.exec(line)?.slice(1))
        .filter(Boolean),
    );
    if (!fields.Package) {
      continue;
    }
    packages.set(fields.Package, fields);
    for (const name of (fields.Provides ?? '')
      .split(',')
      .map((item) => item.trim().split(' ')[0])) {
      if (name && !packages.has(name)) {
        packages.set(name, fields);
      }
    }
  }
  return packages;
}

/** The packages that `roots` need, with the first choice where there are more. */
export function closure(packages, roots) {
  const found = new Set();
  const waiting = [...roots];
  while (waiting.length > 0) {
    const fields = packages.get(waiting.pop());
    if (!fields || found.has(fields)) {
      continue;
    }
    found.add(fields);
    for (const need of [fields.Depends, fields['Pre-Depends']]
      .filter(Boolean)
      .join(',')
      .split(',')) {
      const name = /^\s*([a-z0-9.+-]+)/.exec(need)?.[1];
      if (name) {
        waiting.push(name);
      }
    }
  }
  return [...found];
}

/** The libraries that a 64-bit little-endian ELF file asks for. */
export function neededBy(elf) {
  if (elf.readUInt32BE(0) !== 0x7f454c46 || elf[4] !== 2 || elf[5] !== 1) {
    throw new Error('not a 64-bit ELF file');
  }
  const at = (offset) => Number(elf.readBigUInt64LE(offset));
  const segments = Array.from({ length: elf.readUInt16LE(56) }, (_, index) => {
    const start = at(32) + index * elf.readUInt16LE(54);
    return {
      type: elf.readUInt32LE(start),
      offset: at(start + 8),
      address: at(start + 16),
      size: at(start + 32),
    };
  });
  const dynamic = segments.find((segment) => segment.type === 2);
  if (!dynamic) {
    return [];
  }
  const entries = [];
  for (let start = dynamic.offset; start < dynamic.offset + dynamic.size; start += 16) {
    entries.push([at(start), at(start + 8)]);
  }
  const address = entries.find(([tag]) => tag === 5)[1];
  const load = segments.find(
    ({ type, address: from, size }) => type === 1 && from <= address && address < from + size,
  );
  const strings = address - load.address + load.offset;
  return entries
    .filter(([tag]) => tag === 1)
    .map(([, name]) => {
      const start = strings + name;
      return elf.toString('latin1', start, elf.indexOf(0, start));
    });
}

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');

async function get(url) {
  const response = await fetch(url, { signal: AbortSignal.timeout(300_000) });
  if (!response.ok || !response.url.startsWith('https://')) {
    throw new Error(`${url} answered ${response.status}`);
  }
  return Buffer.from(await response.arrayBuffer());
}

/** The file tree that a package installs, from its `data.tar.xz`. */
function unpack(deb, folder) {
  if (deb.toString('latin1', 0, 8) !== '!<arch>\n') {
    throw new Error('not a package');
  }
  for (let start = 8; start < deb.length;) {
    const size = Number(deb.toString('latin1', start + 48, start + 58));
    const name = deb.toString('latin1', start, start + 16).trim();
    if (/^data\.tar\.xz\/?$/.test(name)) {
      const archive = join(folder, '.data.tar.xz');
      writeFileSync(archive, deb.subarray(start + 60, start + 60 + size));
      execFileSync('tar', ['-xJf', archive, '-C', folder]);
      rmSync(archive);
      return;
    }
    start += 60 + size + (size % 2);
  }
  throw new Error('a package without data.tar.xz');
}

/** Where a path in the tree ends, through links, as a path in the tree. */
function follow(root, start) {
  let path = start;
  for (let steps = 0; steps < 16; steps += 1) {
    const parts = path.split('/');
    let link;
    for (let length = 1; length <= parts.length && !link; length += 1) {
      const part = parts.slice(0, length).join('/');
      const stat = lstatSync(join(root, part), { throwIfNoEntry: false });
      if (!stat) {
        return;
      }
      if (stat.isSymbolicLink()) {
        link = [part, parts.slice(length).join('/')];
      }
    }
    if (!link) {
      return path;
    }
    const to = readlinkSync(join(root, link[0]));
    path = posix.join(
      to.startsWith('/') ? to.slice(1) : posix.join(posix.dirname(link[0]), to),
      link[1],
    );
  }
  throw new Error(`too many links at ${path}`);
}

async function pins(target, archive) {
  const release = (await get(`${archive}dists/${SUITE}/InRelease`)).toString();
  const index = `main/binary-${target.debian}/Packages.xz`;
  const packed = await get(`${archive}dists/${SUITE}/${index}`);
  if (!release.includes(` ${sha256(packed)} `) || !release.includes(` ${index}\n`)) {
    throw new Error(`${index} is not the one that was released`);
  }
  const text = execFileSync('xz', ['-dc'], { input: packed, maxBuffer: 1 << 28 }).toString();
  const packages = readIndex(text);
  const root = mkdtempSync(join(tmpdir(), 'vm-engine-'));
  try {
    const owners = new Map();
    const chosen = [
      ...new Set([
        ...closure(packages, target.roots),
        ...packages.values().filter((fields) => MODULES.test(fields.Package)),
      ]),
    ];
    const debs = [];
    for (let start = 0; start < chosen.length; start += 8) {
      debs.push(
        ...(await Promise.all(
          chosen.slice(start, start + 8).map((fields) => get(archive + fields.Filename)),
        )),
      );
    }
    for (const [number, fields] of chosen.entries()) {
      const deb = debs[number];
      if (sha256(deb) !== fields.SHA256) {
        throw new Error(`${fields.Filename} is not the one in the index`);
      }
      const folder = join(root, String(number));
      mkdirSync(folder);
      unpack(deb, folder);
      for (const entry of readdirSync(folder, { recursive: true, withFileTypes: true })) {
        const path = join(entry.parentPath, entry.name).slice(folder.length + 1);
        if (!entry.isDirectory()) {
          owners.set(path, fields);
        }
      }
      execFileSync('cp', ['-R', `${folder}/.`, join(root, 'all/')], { stdio: 'inherit' });
      rmSync(folder, { recursive: true });
    }
    return choose(target, join(root, 'all'), owners);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

/** Picks the files of the set, and says which package each is in. */
function choose(target, tree, owners) {
  const files = new Map();
  const take = (path, to, mode) => {
    const from = follow(tree, path);
    const fields = from && owners.get(from);
    if (!fields) {
      throw new Error(`no package has ${path}`);
    }
    const bytes = readFileSync(join(tree, from));
    if (!files.has(fields)) {
      files.set(fields, []);
    }
    files.get(fields).push({ from, to, sha256: sha256(bytes), ...(mode && { program: true }) });
    return bytes;
  };
  const libraries = [
    `usr/lib/${target.triplet}`,
    'usr/lib',
    `lib/${target.triplet}`,
    'lib',
    'lib64',
    'usr/lib64',
  ];
  const where = (name) =>
    libraries.map((folder) => `${folder}/${name}`).find((path) => follow(tree, path));
  const waiting = [];
  const program = take(`usr/bin/${target.program}`, 'qemu-system', true);
  waiting.push(...neededBy(program));
  for (const name of target.modules) {
    waiting.push(
      ...neededBy(take(`usr/lib/${target.triplet}/qemu/${name}.so`, `modules/${name}.so`)),
    );
  }
  const seen = new Set();
  while (waiting.length > 0) {
    const name = waiting.pop();
    if (seen.has(name)) {
      continue;
    }
    seen.add(name);
    const path = where(name);
    if (!path) {
      throw new Error(`no package has the library ${name}`);
    }
    waiting.push(...neededBy(take(path, `lib/${name}`)));
    if (name.startsWith('ld-linux')) {
      take(path, 'loader', true);
    }
  }
  take('usr/share/qemu/efi-virtio.rom', 'share/efi-virtio.rom');
  take('usr/share/qemu/keymaps/en-us', 'share/keymaps/en-us');
  for (const path of target.share) {
    take(`usr/share/${path}`, `share/${basename(path)}`);
  }
  for (const [index, path] of target.firmware.entries()) {
    take(`usr/share/${path}`, ['firmware/code.fd', 'firmware/variables.fd'][index]);
  }
  // QEMU looks for a module it lacks where Debian keeps it, and stops when
  // another version is there. An empty file ends the search.
  const absent = readdirSync(join(tree, `usr/lib/${target.triplet}/qemu`))
    .map((file) => file.replace(/\.so$/, ''))
    .filter((name) => !target.modules.includes(name))
    .toSorted();
  const packages = [...files]
    .map(([fields, taken]) => ({
      name: fields.Package,
      version: fields.Version,
      path: fields.Filename,
      bytes: Number(fields.Size),
      sha256: fields.SHA256,
      files: taken.toSorted((a, b) => (a.to < b.to ? -1 : 1)),
    }))
    .toSorted((a, b) => (a.name < b.name ? -1 : 1));
  return {
    version: packages.find(({ name }) => name === target.roots[0]).version,
    absent,
    packages,
  };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const day =
    process.argv[2] ??
    new Date(Date.now() - 86_400_000).toISOString().slice(0, 10).replaceAll('-', '');
  const archive = `https://snapshot.debian.org/archive/debian/${day}T000000Z/`;
  const found = { archive, mirror: 'https://deb.debian.org/debian/' };
  for (const target of targets) {
    found[target.architecture] = await pins(target, archive);
    const { version, packages } = found[target.architecture];
    console.log(
      `${target.architecture}: QEMU ${version}, ${packages.length} packages, ${(packages.reduce((sum, item) => sum + item.bytes, 0) / 1e6).toFixed(0)} MB`,
    );
  }
  mkdirSync(dirname(PINS), { recursive: true });
  writeFileSync(PINS, `${JSON.stringify(found, null, 1)}\n`);
}
