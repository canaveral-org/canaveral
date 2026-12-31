import assert from 'node:assert/strict';
import { createHash, createPublicKey, generateKeyPairSync, verify } from 'node:crypto';
import {
  appendFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { EXECUTABLE } from './console-app.mjs';
import {
  CONTEXT,
  MANIFEST,
  SIGNATURE,
  checkEnvironment,
  checkManifest,
  describe,
  newKeys,
  next,
  promote,
  publicText,
  publish,
  readBuild,
} from './console-update.mjs';

// Made for this run: no key of a real build is ever in the repository.
const pair = () => {
  const { privateKey } = generateKeyPairSync('ed25519');
  return { pem: privateKey.export({ type: 'pkcs8', format: 'pem' }), text: publicText(privateKey) };
};
const PREVIEW = pair();
const STABLE = pair();
const OTHER = pair();
const ENV = {
  CONSOLE_PREVIEW_UPDATE_PUBLIC_KEY: PREVIEW.text,
  CONSOLE_STABLE_UPDATE_PUBLIC_KEY: STABLE.text,
};
const preview = { ...ENV, CONSOLE_UPDATE_KEY: PREVIEW.pem };
const stable = { ...ENV, CONSOLE_UPDATE_KEY: STABLE.pem };

const temporary = (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-console-update-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
};

/** A dev build in `<root>/dev-<number>`, around an app that stands for a notarised one. */
function dev(root, number, { env = preview, keys = `${PREVIEW.text},${STABLE.text}` } = {}) {
  const app = join(root, `app-${number}`);
  const zip = join(root, `${number}.zip`);
  const output = join(root, `dev-${number}`);
  mkdirSync(join(app, 'Contents/MacOS'), { recursive: true });
  writeFileSync(join(app, 'Contents/MacOS', EXECUTABLE), `binary ${keys}`);
  writeFileSync(zip, `archive ${number}`);
  describe({
    app,
    zip,
    output,
    env,
    check: (path, options) => {
      // The key is within reach here, so the app must not run.
      assert.deepEqual([path, options], [app, { signature: 'developer-id', run: false }]);
      return { version: '1.2.3', build: number, commit: String(number % 10).repeat(40) };
    },
  });
  return output;
}

/** Releases in memory, as the GitHub destination handles them. */
function memory() {
  const releases = [];
  const digest = (bytes) => createHash('sha256').update(bytes).digest('hex');
  return {
    releases,
    list: async () => releases.map(({ tag, state, published }) => ({ tag, state, published })),
    find: async (tag) => releases.find((release) => release.tag === tag) ?? { state: 'absent' },
    async createDraft(tag, facts) {
      const release = { tag, state: 'draft', assets: [], ...facts };
      releases.unshift(release);
      return release;
    },
    async upload(release, { name, bytes }) {
      release.assets.push({ name, sha256: digest(bytes), size: bytes.length });
    },
    async publish(release, expected) {
      assert.deepEqual(
        new Map(release.assets.map((asset) => [asset.name, asset.sha256])),
        expected,
      );
      release.state = 'published';
    },
    async remove({ tag }) {
      releases.splice(
        releases.findIndex((release) => release.tag === tag),
        1,
      );
    },
  };
}

test('a build is signed for its own track only', (t) => {
  const root = temporary(t);
  const directory = dev(root, 7);
  const manifest = readBuild(directory, ENV);
  assert.deepEqual(
    { track: manifest.track, build: manifest.build, version: manifest.version },
    { track: 'dev', build: 7, version: '1.2.3' },
  );
  assert.equal(manifest.archive.sha256, createHash('sha256').update('archive 7').digest('hex'));

  // Naming another track breaks the signature, and the preview key signs no stable build.
  const text = readFileSync(join(directory, MANIFEST), 'utf8');
  for (const track of ['nightly', 'stable']) {
    writeFileSync(join(directory, MANIFEST), text.replace('"dev"', `"${track}"`));
    assert.throws(() => readBuild(directory, ENV), /not signed with the key of the/);
  }
  writeFileSync(join(directory, MANIFEST), text);
  const nightly = join(root, 'nightly');
  promote({ from: directory, track: 'nightly', output: nightly, env: preview });
  assert.throws(
    () => promote({ from: nightly, track: 'stable', output: join(root, 'forged'), env: preview }),
    /does not belong to CONSOLE_STABLE_UPDATE_PUBLIC_KEY/,
  );
  assert.throws(
    () => promote({ from: directory, track: 'stable', output: join(root, 'skipped'), env: stable }),
    /comes from nightly, not from dev/,
  );
});

test('promotion keeps the archive and changes only the track', (t) => {
  const root = temporary(t);
  const from = dev(root, 7);
  const nightly = join(root, 'nightly');
  const last = join(root, 'stable');
  promote({ from, track: 'nightly', output: nightly, env: preview });
  promote({ from: nightly, track: 'stable', output: last, env: stable });
  const [before, after] = [readBuild(from, ENV), readBuild(last, ENV)];
  assert.deepEqual(after, { ...before, track: 'stable' });
  assert.deepEqual(
    readFileSync(join(last, after.archive.name)),
    readFileSync(join(from, before.archive.name)),
  );
});

test('a changed archive and a missing or wrong key are refused', (t) => {
  const root = temporary(t);
  const directory = dev(root, 7);
  appendFileSync(join(directory, readBuild(directory, ENV).archive.name), '!');
  assert.throws(() => readBuild(directory, ENV), /does not match update\.json/);
  assert.throws(
    () => dev(root, 8, { env: { ...ENV, CONSOLE_UPDATE_KEY: OTHER.pem } }),
    /does not belong to/,
  );
  assert.throws(() => dev(root, 9, { env: ENV }), /CONSOLE_UPDATE_KEY is empty/);
  assert.throws(
    () => dev(root, 10, { env: { ...ENV, CONSOLE_UPDATE_KEY: 'secret words' } }),
    (error) => /not a private key/.test(error.message) && !error.message.includes('secret words'),
  );
  assert.throws(
    () => dev(root, 11, { env: { CONSOLE_UPDATE_KEY: PREVIEW.pem } }),
    /CONSOLE_PREVIEW_UPDATE_PUBLIC_KEY is empty/,
  );
  // An app that could never update again is not described at all.
  assert.throws(() => dev(root, 12, { keys: PREVIEW.text }), /without the current update keys/);
});

test('the key of a track can be replaced while old builds still update', (t) => {
  const root = temporary(t);
  const both = { ...ENV, CONSOLE_PREVIEW_UPDATE_PUBLIC_KEY: `${PREVIEW.text},${OTHER.text}` };
  const keys = `${PREVIEW.text},${OTHER.text},${STABLE.text}`;
  assert.equal(
    readBuild(dev(root, 7, { env: { ...both, CONSOLE_UPDATE_KEY: PREVIEW.pem }, keys }), both)
      .build,
    7,
  );
  assert.equal(
    readBuild(dev(root, 8, { env: { ...both, CONSOLE_UPDATE_KEY: OTHER.pem }, keys }), both).build,
    8,
  );
});

test('a build becomes a release of its own and old previews go', async (t) => {
  const root = temporary(t);
  const destination = memory();
  for (const number of [1, 2, 3]) {
    await publish({ assets: dev(root, number), destination, env: ENV, keep: { dev: 2 } });
  }
  assert.deepEqual(
    destination.releases.map(({ tag, state, prerelease }) => ({ tag, state, prerelease })),
    [
      { tag: 'console-dev-3', state: 'published', prerelease: true },
      { tag: 'console-dev-2', state: 'published', prerelease: true },
    ],
  );
  // GitHub would refuse a release at a commit with other workflows, so the notes name it.
  assert.equal(destination.releases[0].commit, undefined);
  assert.match(destination.releases[0].body, /Built from 3{40}\./);
  // A run that is started again does not put an older build after a newer one.
  await assert.rejects(
    publish({ assets: join(root, 'dev-1'), destination, env: ENV }),
    /already has build 3, which is newer than 1/,
  );
  // The manifest goes last, so a release that has it is complete.
  assert.equal(destination.releases[0].assets.at(-1).name, MANIFEST);
  // A repeat changes nothing, and other bytes under the same tag are refused.
  assert.deepEqual(
    await publish({ assets: join(root, 'dev-3'), destination, env: ENV, keep: { dev: 2 } }),
    { tag: 'console-dev-3', removed: [] },
  );
  destination.releases[0].assets[0].sha256 = '0'.repeat(64);
  await assert.rejects(
    publish({ assets: join(root, 'dev-3'), destination, env: ENV }),
    /different bytes/,
  );
  // Nothing is published without a valid signature.
  writeFileSync(join(root, 'dev-2', SIGNATURE), 'AAAA\n');
  await assert.rejects(
    publish({ assets: join(root, 'dev-2'), destination: memory(), env: ENV }),
    /is not signed/,
  );
});

test('a track takes a newer build of the track before it, never an older one', async () => {
  const destination = memory();
  const add = (tag, state = 'published') => destination.releases.push({ tag, state });
  assert.equal(await next({ destination, track: 'nightly' }), null);
  for (const tag of ['console-dev-9', 'console-dev-10', 'console-nightly-9', 'v1.0.0']) {
    add(tag);
  }
  add('console-dev-11', 'draft');
  assert.deepEqual(await next({ destination, track: 'nightly' }), {
    build: 10,
    tag: 'console-dev-10',
  });
  assert.deepEqual(await next({ destination, track: 'stable', build: 9 }), {
    build: 9,
    tag: 'console-nightly-9',
  });
  await assert.rejects(next({ destination, track: 'stable', build: 10 }), /no nightly build 10/);
  add('console-nightly-10');
  assert.equal(await next({ destination, track: 'nightly' }), null);
  add('console-stable-10');
  await assert.rejects(next({ destination, track: 'stable', build: 9 }), /already has build 10/);
  await assert.rejects(next({ destination, track: 'dev' }), /comes from a merge/);
});

test('nightly takes the last dev build of an earlier day', async () => {
  const destination = memory();
  const day = 24 * 60 * 60 * 1000;
  const add = (tag, published) => destination.releases.push({ tag, state: 'published', published });
  add('console-dev-12', 2 * day + 5);
  assert.equal(await next({ destination, track: 'nightly', before: 2 * day }), null);
  add('console-dev-11', 2 * day - 5);
  add('console-dev-10', day + 5);
  assert.equal((await next({ destination, track: 'nightly', before: 2 * day })).build, 11);
  // A build that someone promoted by hand is not followed by an older one.
  add('console-nightly-12', 2 * day + 9);
  assert.equal(await next({ destination, track: 'nightly', before: 2 * day }), null);
});

test('a signing environment that another branch could reach is refused', async () => {
  const check = (environment, policies = [{ name: 'main', type: 'branch' }], approval = false) =>
    checkEnvironment({
      name: 'console-signing',
      approval,
      get: async (path) =>
        path.endsWith('policies') ? { branch_policies: policies } : environment,
    });
  const limited = {
    deployment_branch_policy: { custom_branch_policies: true, protected_branches: false },
    protection_rules: [],
  };
  await check(limited);
  await assert.rejects(check(null), /no console-signing environment/);
  await assert.rejects(check({ deployment_branch_policy: null }), /not limited to main/);
  await assert.rejects(
    check({
      deployment_branch_policy: { custom_branch_policies: false, protected_branches: true },
    }),
    /not limited to main/,
  );
  await assert.rejects(
    check(limited, [
      { name: 'main', type: 'branch' },
      { name: 'feat/*', type: 'branch' },
    ]),
    /not limited to main/,
  );
  await assert.rejects(check(limited, [{ name: 'main', type: 'tag' }]), /not limited to main/);
  await assert.rejects(check(limited, undefined, true), /needs a required reviewer/);
  await check(
    {
      ...limited,
      protection_rules: [{ type: 'required_reviewers', reviewers: [{ type: 'User' }] }],
    },
    undefined,
    true,
  );
});

test('new keys go to GitHub only, each private half to its own environment', () => {
  const calls = [];
  const run =
    (existing, tags = []) =>
    (command, args, input) => {
      calls.push({ args, input });
      if (args[1]?.includes('/matching-refs/')) {
        return JSON.stringify(tags);
      }
      return args[1] === 'list' ? JSON.stringify(existing) : '';
    };
  const printed = newKeys({ repository: 'o/r', run: run([]) });
  const secrets = calls
    .filter(({ args }) => args[0] === 'secret')
    .map(({ args, input }) => ({ name: args[2], environment: args.at(-1), input }));
  assert.deepEqual(
    secrets.map(({ name, environment }) => [name, environment]),
    [
      ['CONSOLE_PREVIEW_UPDATE_KEY', 'console-signing'],
      ['CONSOLE_STABLE_UPDATE_KEY', 'release-signing'],
    ],
  );
  for (const { input } of secrets) {
    assert.match(input, /BEGIN PRIVATE KEY/);
    assert.ok(printed.includes(publicText(input)));
    // Not on a command line, where another program could read it, and not on the screen.
    assert.ok(!printed.includes(input) && calls.every(({ args }) => !args.includes(input)));
  }
  const both = ['CONSOLE_PREVIEW_UPDATE_PUBLIC_KEY', 'CONSOLE_STABLE_UPDATE_PUBLIC_KEY'];
  assert.deepEqual(
    calls
      .filter(({ args }) => args[0] === 'variable' && args[1] === 'set')
      .slice(-2)
      .map(({ args }) => [args[2], args.at(-1)]),
    both.map((name) => [name, 'console-signing']),
  );
  assert.throws(
    () => newKeys({ repository: 'o/r', run: run(both.map((name) => ({ name }))) }),
    /strand every installed Console/,
  );
  // A run that stopped part way can be repeated, and a missing environment stops it before anything is set.
  assert.doesNotThrow(() => newKeys({ repository: 'o/r', run: run([{ name: both[0] }]) }));
  // Once a build is out, a lost variable is no reason for new keys.
  calls.length = 0;
  assert.throws(
    () =>
      newKeys({
        repository: 'o/r',
        run: run([{ name: both[0] }], [{ ref: 'refs/tags/console-dev-1' }]),
      }),
    /published already/,
  );
  assert.ok(!calls.some(({ args }) => args[1] === 'set'));
  calls.length = 0;
  assert.throws(
    () =>
      newKeys({
        repository: 'o/r',
        run: (command, args) => {
          calls.push({ args });
          throw new Error('404');
        },
      }),
    /404/,
  );
  assert.deepEqual(
    calls.map(({ args }) => args[0]),
    ['api'],
  );
});

// The Console's own tests read this fixture too, so a change to the format or
// to what is signed fails in both places instead of stranding installed apps.
test('the signed description that the Console reads keeps its form', () => {
  const {
    public_key: key,
    manifest,
    signature,
  } = JSON.parse(readFileSync(new URL('./fixtures/console-update.json', import.meta.url)));
  assert.equal(`${JSON.stringify(checkManifest(JSON.parse(manifest)), null, 2)}\n`, manifest);
  const publicKey = createPublicKey({
    format: 'jwk',
    key: { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(key, 'base64').toString('base64url') },
  });
  assert.ok(
    verify(null, Buffer.from(CONTEXT + manifest), publicKey, Buffer.from(signature, 'base64')),
  );
});
