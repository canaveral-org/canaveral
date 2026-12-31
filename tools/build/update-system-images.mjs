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

const LIST = resolve(
  fileURLToPath(import.meta.url),
  '../../../src/core/compute/images/listed.json',
);
const architectures = [
  ['x86_64', 'amd64'],
  ['aarch64', 'arm64'],
];

const ubuntu = (version, codename) => ({
  system: 'ubuntu',
  version,
  name: `Ubuntu ${version} LTS`,
  index: `https://cloud-images.ubuntu.com/releases/${codename}/`,
  build: /href="release-(\d{8}(?:\.\d+)?)\/"/g,
  folder: (_, build) => `release-${build}/`,
  sums: () => 'SHA256SUMS',
  algorithm: 'sha256',
  file: ([, arch]) => `ubuntu-${version}-server-cloudimg-${arch}.img`,
});
const debian = (version, codename) => ({
  system: 'debian',
  version,
  name: `Debian ${version}`,
  index: `https://cloud.debian.org/images/cloud/${codename}/`,
  build: /href="(\d{8}-\d+)\/"/g,
  folder: (_, build) => `${build}/`,
  sums: () => 'SHA512SUMS',
  algorithm: 'sha512',
  file: ([, arch], build) => `debian-${version}-generic-${arch}-${build}.qcow2`,
});
// Fedora's own server gives the checksum. The download goes to a mirror nearby.
const fedora = (version) => ({
  system: 'fedora',
  version,
  name: `Fedora ${version}`,
  index: `https://dl.fedoraproject.org/pub/fedora/linux/releases/${version}/Cloud/x86_64/images/`,
  build: new RegExp(`href="Fedora-Cloud-(${version}-\\d+\\.\\d+)-x86_64-CHECKSUM"`, 'g'),
  folder: ([arch]) => `../../${arch}/images/`,
  sums: ([arch], build) => `Fedora-Cloud-${build}-${arch}-CHECKSUM`,
  algorithm: 'sha256',
  file: ([arch], build) => `Fedora-Cloud-Base-Generic-${build}.${arch}.qcow2`,
  mirrors: 'https://download.fedoraproject.org/',
});
const systems = [
  ubuntu('26.04', 'resolute'),
  ubuntu('24.04', 'noble'),
  debian('13', 'trixie'),
  fedora('45'),
];

/** The checksum that a publisher's list gives for exactly this file. */
export function checksumOf(sums, file, algorithm) {
  const digits = { sha256: 64, sha512: 128 }[algorithm];
  const found = sums
    .split('\n')
    .map((line) => {
      const plain = /^([0-9a-f]+) [ *](.+)$/.exec(line);
      if (plain) {
        return { sum: plain[1], name: plain[2] };
      }
      const named = /^(SHA\d+) \((.+)\) = ([0-9a-f]+)$/.exec(line);
      return named?.[1].toLowerCase() === algorithm ? { sum: named[3], name: named[2] } : {};
    })
    .filter(({ name }) => name === file);
  if (found.length !== 1 || found[0].sum.length !== digits) {
    throw new Error(`No single ${algorithm} checksum for ${file}`);
  }
  return `${algorithm}:${found[0].sum}`;
}

/** The newest build. Its numbers count: 45-1.10 comes after 45-1.4. */
export function newestBuild(builds) {
  return [...builds].toSorted((a, b) => a.localeCompare(b, 'en', { numeric: true })).at(-1);
}

/** A stable UUID (version 8) made from the checksum. */
export function idOf(checksum) {
  const hex = checksum.split(':')[1].slice(0, 32).split('');
  hex[12] = '8';
  hex[16] = '89ab'[Number.parseInt(hex[16], 16) & 3];
  return hex.join('').replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5');
}

/** Adds the found images. Older builds of the same system stay, superseded. */
export function merge(list, found) {
  const same = (a, b) =>
    a.system === b.system && a.version === b.version && a.architecture === b.architecture;
  const ids = new Set(found.map((image) => image.id));
  const older = list
    .filter((image) => !ids.has(image.id))
    .map((image) =>
      found.some((next) => same(image, next)) ? { ...image, superseded: true } : image,
    );
  return [...found, ...older];
}

async function get(url, method = 'GET') {
  const response = await fetch(url, { method, signal: AbortSignal.timeout(30_000) });
  if (!response.ok || !response.url.startsWith('https://')) {
    throw new Error(`${url} answered ${response.status}`);
  }
  return response;
}

async function newest(system) {
  const page = await (await get(system.index)).text();
  const build = newestBuild([...page.matchAll(system.build)].map((match) => match[1]));
  if (!build) {
    throw new Error(`No dated build at ${system.index}`);
  }
  return Promise.all(
    architectures.map(async (arch) => {
      const folder = new URL(system.folder(arch, build), system.index).href;
      const file = system.file(arch, build);
      const sums = await (await get(folder + system.sums(arch, build))).text();
      const checksum = checksumOf(sums, file, system.algorithm);
      const size = Number((await get(folder + file, 'HEAD')).headers.get('content-length'));
      if (!Number.isSafeInteger(size) || size <= 0) {
        throw new Error(`No length for ${file}`);
      }
      return {
        id: idOf(checksum),
        system: system.system,
        version: system.version,
        name: system.name,
        build,
        architecture: arch[0],
        url:
          (system.mirrors ? new URL(new URL(folder).pathname, system.mirrors).href : folder) + file,
        checksum,
        size,
        packing: 'qcow2',
        superseded: false,
      };
    }),
  );
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const target = process.argv[2] ?? LIST;
  let list = [];
  try {
    list = JSON.parse(readFileSync(target, 'utf8'));
  } catch (error) {
    if (error.code !== 'ENOENT') {
      throw error;
    }
  }
  const found = (await Promise.all(systems.map(newest))).flat();
  writeFileSync(target, `${JSON.stringify(merge(list, found), null, 2)}\n`);
  console.log(
    found.map((image) => `${image.name} ${image.architecture} ${image.build}`).join('\n'),
  );
}
