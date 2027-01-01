// Makes the optional runtime `containers` of a release: containerd and runc as
// Canaveral pins them, with the licenses of everything in them.
//
//   node runtime-containers.mjs VERSION ARCH FOLDER [DOWNLOADS]
//
// ARCH is arm64 or x86-64. Downloads go to DOWNLOADS, and a file that is there
// already is used again. Everything is checked against its pin first. It needs
// tar, xz and mkfs.erofs.
import { execFileSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const id = 'containers';
const here = (path) => fileURLToPath(new URL(path, import.meta.url));
/// The pins belong to the checkout that canaverald comes from: the one that
/// somebody names, this one, or the one that the lab mounts apart.
export function pinsFile(
  named = process.env.CANAVERAL_CORE_SRC,
  own = here('../../../..'),
  mounted = '/core',
) {
  const file = 'src/core/compute/backends/container/runtime-pins.json';
  const roots = named ? [named] : [own, mounted];
  const found = roots.map((root) => join(root, file)).find((path) => existsSync(path));
  if (!found) {
    throw new Error(`No ${file} in ${roots.join(' or ')}`);
  }
  return found;
}
const json = (path) => JSON.parse(readFileSync(path, 'utf8'));
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
/// What PinnedRuntime of the container backend looks for.
export const programs = ['containerd', 'ctr', 'containerd-shim-runc-v2', 'runc'];
const processors = { arm64: 'aarch64', 'x86-64': 'x86_64' };

/// The programs for ARCH and the sources that hold their licenses.
export function inputs(arch, pins, { sources }) {
  const own = Object.hasOwn(processors, arch) ? pins[processors[arch]] : undefined;
  const pin = (name) => {
    const found = own?.find((entry) => entry.name === name);
    if (!found) {
      throw new Error(`No pinned ${name} for ${arch}`);
    }
    return found;
  };
  const engine = pin('containerd');
  const runc = pin('runc');
  for (const { name, version } of [engine, runc]) {
    if (!sources.some((source) => source.name === name && source.version === version)) {
      throw new Error(`runtime-containers.json has no source of ${name} ${version}`);
    }
  }
  return { engine, runc, sources };
}

/// What a program says it was linked from and that has no source here. Go and Rust
/// name themselves, and Rust also the crates whose code can stop the program.
export function unnamed(program, sources) {
  const text = program.toString('latin1');
  const found = [
    ...[...text.matchAll(/\bgo(1\.\d+\.\d+)\b/g)].map((match) => `go ${match[1]}`),
    ...[...text.matchAll(/rustc version (\d+\.\d+\.\d+)/g)].map((match) => `rust ${match[1]}`),
    ...[...text.matchAll(/\/([a-z0-9_-]+?)-(\d+\.\d+\.\d+)\/src\//g)].map(
      (match) => `${match[1]} ${match[2]}`,
    ),
  ];
  const known = new Set(sources.map(({ name, version }) => `${name} ${version}`));
  return [...new Set(found)].filter((name) => !known.has(name));
}

export function checked({ url, bytes, sha256: expected }, content) {
  if (content.length !== bytes || sha256(content) !== expected) {
    throw new Error(`${url} is not the pinned file`);
  }
  return content;
}

async function download(pin, folder) {
  const path = join(folder, `${pin.sha256.slice(0, 16)}-${basename(new URL(pin.url).pathname)}`);
  if (!existsSync(path)) {
    const answer = await fetch(pin.url, { signal: AbortSignal.timeout(300_000) });
    if (!answer.ok) {
      throw new Error(`${pin.url}: ${answer.status}`);
    }
    // Another build can use the same folder.
    const part = `${path}.${randomUUID()}.new`;
    try {
      const content = checked(pin, Buffer.from(await answer.arrayBuffer()));
      writeFileSync(part, content, { flag: 'wx' });
      renameSync(part, path);
    } finally {
      rmSync(part, { force: true });
    }
  }
  checked(pin, readFileSync(path));
  return path;
}

const licenseFile = /(?:^|\/)(?:licen[cs]e|copying|notice|unlicense)[^/]*$/i;
/// The license texts in the sources, each once with everybody who uses it.
export function licenses(found) {
  const texts = new Map();
  for (const { owner, text } of found) {
    texts.set(text.trim(), [...new Set([...(texts.get(text.trim()) ?? []), owner])]);
  }
  return [...texts]
    .map(([text, owners]) => `\n${'-'.repeat(78)}\n${owners.join(', ')}\n\n${text}\n`)
    .join('');
}

function licensesOf({ name, version, text }, archive) {
  if (text) {
    return [{ owner: `${name} ${version}`, text: readFileSync(archive, 'utf8') }];
  }
  const tar = (...options) =>
    execFileSync('tar', [...options, '-f', archive], { maxBuffer: 1 << 28, encoding: 'utf8' });
  // Tests and bindings are in no program.
  const files = tar('-t')
    .split('\n')
    .filter((path) => licenseFile.test(path) && !/\/(?:contrib|tests?|testdata)\//.test(path));
  if (!files.some((path) => path.split('/').length === 2)) {
    throw new Error(`No license text for ${name} ${version}`);
  }
  return files.toSorted().map((path) => {
    const parts = path.split('/').slice(1, -1);
    const owner = parts[0] === 'vendor' ? parts.slice(1).join('/') : `${name} ${version}`;
    return { owner, text: execFileSync('tar', ['-xO', '-f', archive, path], { encoding: 'utf8' }) };
  });
}

/// An image with only empty folders, for the container that the check runs. It is
/// the same for everyone who makes it.
export function checkImage(arch, folder, output) {
  const blobs = join(folder, 'image/blobs/sha256');
  mkdirSync(blobs, { recursive: true });
  const fixed =
    '-c --format=ustar --sort=name --mtime=@0 --mode=u=rwX,go=rX --owner=0 --group=0 --numeric-owner';
  const pack = (from, to) =>
    execFileSync('tar', fixed.split(' ').concat('-f', to, '-C', from, '.'));
  const layer = join(folder, 'layer');
  for (const name of ['dev', 'proc', 'sys', 'usr']) {
    mkdirSync(join(layer, name), { recursive: true });
  }
  for (const name of ['bin', 'lib', 'lib64']) {
    symlinkSync(`usr/${name}`, join(layer, name));
  }
  pack(layer, join(folder, 'layer.tar'));
  const blob = (kind, content) => {
    const digest = sha256(content);
    writeFileSync(join(blobs, digest), content);
    const mediaType = `application/vnd.oci.image.${kind}`;
    return { mediaType, digest: `sha256:${digest}`, size: content.length };
  };
  const text = (kind, value) => blob(kind, Buffer.from(JSON.stringify(value)));
  const files = blob('layer.v1.tar', readFileSync(join(folder, 'layer.tar')));
  const config = text('config.v1+json', {
    architecture: arch === 'arm64' ? 'arm64' : 'amd64',
    os: 'linux',
    config: {},
    rootfs: { type: 'layers', diff_ids: [files.digest] },
  });
  const mediaType = 'application/vnd.oci.image.manifest.v1+json';
  const manifest = text('manifest.v1+json', {
    schemaVersion: 2,
    mediaType,
    config,
    layers: [files],
  });
  const annotations = { 'io.containerd.image.name': 'canaveral.local/check:1' };
  const root = (name, value) => writeFileSync(join(folder, 'image', name), JSON.stringify(value));
  root('oci-layout', { imageLayoutVersion: '1.0.0' });
  root('index.json', { schemaVersion: 2, manifests: [{ ...manifest, annotations }] });
  pack(join(folder, 'image'), output);
}

async function make(version, arch, folder, downloads) {
  const { engine, runc, sources } = inputs(
    arch,
    json(pinsFile()),
    json(here('runtime-containers.json')),
  );
  const tree = mkdtempSync(join(tmpdir(), 'runtime-containers-'));
  try {
    const files = downloads ?? join(tree, 'downloads');
    mkdirSync(files, { recursive: true });
    const [archive, program, ...texts] = await Promise.all(
      [engine, runc, ...sources].map((pin) => download(pin, files)),
    );
    const root = join(tree, 'root');
    const own = join(root, 'usr/lib/canaveral-runtimes', id);
    const release = join(root, 'usr/lib/extension-release.d');
    mkdirSync(join(own, 'bin'), { recursive: true });
    mkdirSync(release, { recursive: true });
    const packed = programs.filter((name) => name !== 'runc').map((name) => `bin/${name}`);
    execFileSync('tar', ['-x', '-z', '--no-same-owner', '-f', archive, '-C', own, ...packed]);
    writeFileSync(join(own, 'bin/runc'), readFileSync(program));
    for (const name of programs) {
      chmodSync(join(own, 'bin', name), 0o755);
      const missing = unnamed(readFileSync(join(own, 'bin', name)), sources);
      if (missing.length > 0) {
        throw new Error(
          `runtime-containers.json has no source of ${missing.join(', ')}, which is in ${name}`,
        );
      }
    }
    const digests = programs.map((name) => [name, sha256(readFileSync(join(own, 'bin', name)))]);
    writeFileSync(
      join(own, 'receipt.json'),
      JSON.stringify({ version: engine.version, programs: Object.fromEntries(digests) }),
    );
    writeFileSync(join(own, 'check'), readFileSync(here('runtime-containers.check')));
    chmodSync(join(own, 'check'), 0o755);
    checkImage(arch, join(tree, 'check'), join(own, 'check.tar'));
    const links = sources.map(({ name, version: of, url }) => `  ${name} ${of}: ${url}\n`).join('');
    const all = sources.flatMap((source, index) => licensesOf(source, texts[index]));
    writeFileSync(
      join(own, 'licenses'),
      `This runtime holds the unchanged programs that containerd and runc publish.\nTheir sources:\n${links}${licenses(all)}`,
    );
    writeFileSync(
      join(release, `extension-release.canaveral-runtime-${id}`),
      `ID=debian\nSYSEXT_LEVEL=${version}\nARCHITECTURE=${arch}\n`,
    );
    execFileSync('chmod', ['-R', 'u=rwX,go=rX', root]);
    mkdirSync(folder, { recursive: true });
    const image = join(folder, `runtime-${id}-${arch}`);
    execFileSync(
      'mkfs.erofs',
      ['--quiet', '-zlz4hc', '-C65536', '-T0', '-U', 'clear', '--all-root', `${image}.raw`, root],
      { stdio: 'inherit' },
    );
    const description = {
      schema: 1,
      id,
      title: 'Containers',
      version,
      arch,
      // The images get at least 4 GB, and the machine keeps as much.
      needs: { virtualization: false, memoryMiB: 1024, diskMiB: 7680 },
    };
    writeFileSync(`${image}.json`, `${JSON.stringify(description)}\n`);
  } finally {
    rmSync(tree, { recursive: true, force: true });
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [version, arch, folder, downloads] = process.argv.slice(2);
  if (!/^[A-Za-z0-9][A-Za-z0-9.-]*$/.test(version ?? '') || !folder || process.argv.length > 6) {
    throw new Error('Usage: runtime-containers.mjs VERSION ARCH FOLDER [DOWNLOADS]');
  }
  await make(version, arch, folder, downloads);
}
