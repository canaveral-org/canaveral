/** CycloneDX bill of materials for one release archive. */
import { createHash } from 'node:crypto';

/**
 * Describe the binaries, every package linked into them and the Rust standard
 * library. `std` is `{ version, notices: { name, sha256 } }`: the toolchain
 * version and the notices file the archive carries for it. The document has
 * no timestamp. A program that a binary carries has a standard library of its
 * own: `page` is `{ std, fonts }` of the Console for a browser, with its fonts
 * as `{ name, sha256 }`. The serial number comes from the content, so the same inputs
 * give the same bytes.
 */
export function createSbom({ name, version, binaries, closure, std, page }) {
  const roots = new Map(Object.entries(closure.roots).map(([binary, key]) => [key, binary]));
  const carried = new Set(closure.carried);
  if (carried.size > 0 && !page) {
    throw new Error('Describe what the carried program is made of.');
  }
  const standard = `rust-std@${std.version}`;
  const inside =
    page &&
    `${page.std.version === std.version ? 'canaveral-console:' : ''}rust-std@${page.std.version}`;
  const fonts = page?.fonts ?? [];
  const own = new Set([standard, inside, ...fonts.map((font) => font.name)]);
  const reference = (key) => {
    if (own.has(key)) {
      return key;
    }
    if (roots.has(key)) {
      return roots.get(key);
    }
    return closure.packages.get(key).registry ? `pkg:cargo/${key}` : key;
  };
  const components = [];
  const dependencies = [{ ref: name, dependsOn: [...roots.values()].toSorted() }];
  for (const [key, item] of closure.packages) {
    const binary = roots.get(key);
    let alsoIn = [];
    if (binary) {
      alsoIn = [standard];
    } else if (carried.has(key)) {
      alsoIn = [inside, ...fonts.map((font) => font.name)];
    }
    components.push({
      type: binary || carried.has(key) ? 'application' : 'library',
      'bom-ref': reference(key),
      name: binary ?? item.name,
      version: binary ? version : item.version,
      ...(binary
        ? {
            hashes: [
              { alg: 'SHA-256', content: binaries.find((file) => file.name === binary).sha256 },
            ],
          }
        : {}),
      // The registry package's checksum, as pinned by Cargo.lock.
      ...(item.registry ? { hashes: [{ alg: 'SHA-256', content: item.sha256 }] } : {}),
      ...(item.license ? { licenses: [{ expression: item.license }] } : {}),
      ...(item.registry ? { purl: `pkg:cargo/${key}` } : {}),
    });
    dependencies.push({
      ref: reference(key),
      dependsOn: [...item.dependencies, ...alsoIn].map(reference).toSorted(),
    });
  }
  // Every binary links the standard library. Its licences are those of the
  // library and the packages it vendors, collected in the notices file.
  components.push({
    type: 'library',
    'bom-ref': standard,
    name: 'rust-std',
    version: std.version,
    licenses: [{ license: { name: `Rust standard library notices in ${std.notices.name}` } }],
    properties: [{ name: 'canaveral:notices:sha256', value: std.notices.sha256 }],
  });
  dependencies.push({ ref: standard, dependsOn: [] });
  if (carried.size > 0) {
    components.push({
      type: 'library',
      'bom-ref': inside,
      name: 'rust-std',
      version: page.std.version,
      licenses: [
        {
          license: {
            name: `Rust standard library notices in ${page.std.notices.name} of the page that canaverald serves`,
          },
        },
      ],
    });
    for (const font of fonts) {
      components.push({
        type: 'file',
        'bom-ref': font.name,
        name: font.name,
        hashes: [{ alg: 'SHA-256', content: font.sha256 }],
        licenses: [{ expression: 'OFL-1.1' }],
      });
    }
    for (const ref of [inside, ...fonts.map((font) => font.name)]) {
      dependencies.push({ ref, dependsOn: [] });
    }
  }
  const content = {
    metadata: {
      component: {
        type: 'application',
        'bom-ref': name,
        name: 'canaveral',
        version,
        licenses: [{ expression: 'MIT' }],
      },
    },
    components,
    dependencies,
  };
  const digest = createHash('sha256').update(JSON.stringify(content)).digest();
  digest[6] = (digest[6] & 0x0f) | 0x80;
  digest[8] = (digest[8] & 0x3f) | 0x80;
  const serialNumber = `urn:uuid:${digest
    .toString('hex', 0, 16)
    .replace(/^(.{8})(.{4})(.{4})(.{4})/, '$1-$2-$3-$4-')}`;
  return Buffer.from(
    `${JSON.stringify(
      { bomFormat: 'CycloneDX', specVersion: '1.6', serialNumber, version: 1, ...content },
      null,
      2,
    )}\n`,
  );
}
