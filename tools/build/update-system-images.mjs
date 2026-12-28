#!/usr/bin/env node
// Rewrites the pins of the listed system images from the publishers' own
// dated checksum files. Run it, read the diff and open a pull request:
//
//   node tools/build/update-system-images.mjs
//
// A listed image never disappears: machines refer to it by ID. When a newer
// build of the same system arrives, the older one is marked as superseded.
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const LIST = resolve(fileURLToPath(import.meta.url), '../../../src/core/compute/images/listed.json');
const architectures = [['x86_64', 'amd64'], ['aarch64', 'arm64']];

const ubuntu = (version, codename) => ({
  system: 'ubuntu', version, name: `Ubuntu ${version} LTS`,
  index: `https://cloud-images.ubuntu.com/releases/${codename}/`,
  build: /href="release-(\d{8}(?:\.\d+)?)\/"/g,
  folder: build => `release-${build}/`,
  sums: ['SHA256SUMS', 'sha256'],
  file: arch => `ubuntu-${version}-server-cloudimg-${arch}.img`,
});
const debian = (version, codename) => ({
  system: 'debian', version, name: `Debian ${version}`,
  index: `https://cloud.debian.org/images/cloud/${codename}/`,
  build: /href="(\d{8}-\d+)\/"/g,
  folder: build => `${build}/`,
  sums: ['SHA512SUMS', 'sha512'],
  file: (arch, build) => `debian-${version}-generic-${arch}-${build}.qcow2`,
});
const systems = [ubuntu('26.04', 'resolute'), ubuntu('24.04', 'noble'), debian('13', 'trixie')];

/** The checksum that a publisher's list gives for exactly this file. */
export function checksumOf(sums, file, algorithm) {
  const digits = { sha256: 64, sha512: 128 }[algorithm];
  const found = sums.split('\n').map(line => /^([0-9a-f]+) [ *](.+)$/.exec(line)).filter(match => match?.[2] === file);
  if (found.length !== 1 || found[0][1].length !== digits) throw new Error(`No single ${algorithm} checksum for ${file}`);
  return `${algorithm}:${found[0][1]}`;
}

/** A stable UUID (version 8) made from the checksum. */
export function idOf(checksum) {
  const hex = checksum.split(':')[1].slice(0, 32).split('');
  hex[12] = '8';
  hex[16] = '89ab'[parseInt(hex[16], 16) & 3];
  return hex.join('').replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5');
}

/** Adds the found images. Older builds of the same system stay, superseded. */
export function merge(list, found) {
  const same = (a, b) => a.system === b.system && a.version === b.version && a.architecture === b.architecture;
  const ids = new Set(found.map(image => image.id));
  const older = list.filter(image => !ids.has(image.id))
    .map(image => (found.some(next => same(image, next)) ? { ...image, superseded: true } : image));
  return [...found, ...older];
}

async function get(url, method = 'GET') {
  const response = await fetch(url, { method, signal: AbortSignal.timeout(30_000) });
  if (!response.ok || !response.url.startsWith('https://')) throw new Error(`${url} answered ${response.status}`);
  return response;
}

async function newest(system) {
  const page = await (await get(system.index)).text();
  const build = [...page.matchAll(system.build)].map(match => match[1]).sort().at(-1);
  if (!build) throw new Error(`No dated build at ${system.index}`);
  const folder = system.index + system.folder(build);
  const [sumsFile, algorithm] = system.sums;
  const sums = await (await get(folder + sumsFile)).text();
  return Promise.all(architectures.map(async ([architecture, arch]) => {
    const file = system.file(arch, build);
    const checksum = checksumOf(sums, file, algorithm);
    const size = Number((await get(folder + file, 'HEAD')).headers.get('content-length'));
    if (!Number.isSafeInteger(size) || size <= 0) throw new Error(`No length for ${file}`);
    return {
      id: idOf(checksum), system: system.system, version: system.version, name: system.name, build,
      architecture, url: folder + file, checksum, size, packing: 'qcow2', superseded: false,
    };
  }));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const target = process.argv[2] ?? LIST;
  let list = [];
  try {
    list = JSON.parse(readFileSync(target, 'utf8'));
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
  }
  const found = (await Promise.all(systems.map(newest))).flat();
  writeFileSync(target, `${JSON.stringify(merge(list, found), null, 2)}\n`);
  console.log(found.map(image => `${image.name} ${image.architecture} ${image.build}`).join('\n'));
}
