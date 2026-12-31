#!/usr/bin/env node
/**
 * The updates of Canaveral Console: a signed description of each build, and
 * the GitHub release that carries it.
 *
 * The Console installs a build only when `update.json` is signed with a key
 * that is compiled into the Console, names the person's track and matches the
 * archive. That key is not Apple's: a Developer ID signature alone never makes
 * an update. Dev and nightly share one key and stable has its own, so what
 * signs after every merge cannot make a stable build.
 *
 * A build is made once. Nightly and stable are the same archive under another
 * signed description, so what people get is what was tried.
 */
import { spawnSync } from 'node:child_process';
import {
  createHash,
  createPrivateKey,
  createPublicKey,
  generateKeyPairSync,
  sign,
  verify,
} from 'node:crypto';
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

import { TARGETS } from './assets.mjs';
import { EXECUTABLE, TARGET, checkApp, zipName } from './console-app.mjs';
import { GitHubDestination, checkAssets } from './publish.mjs';
import { parseVersion } from './version.mjs';

export const MANIFEST = 'update.json';
export const SIGNATURE = 'update.json.sig';
/** Signed before the manifest's bytes, so the signature means nothing elsewhere. */
export const CONTEXT = 'canaveral-console-update-v1\n';
/** The key that signs each track, by the variable that holds its public half. */
export const TRACKS = {
  dev: 'CONSOLE_PREVIEW_UPDATE_PUBLIC_KEY',
  nightly: 'CONSOLE_PREVIEW_UPDATE_PUBLIC_KEY',
  stable: 'CONSOLE_STABLE_UPDATE_PUBLIC_KEY',
};
/** The track whose newest build each other track takes. */
export const SOURCES = { nightly: 'dev', stable: 'nightly' };
/** How many releases of a track stay up. Every stable build stays. */
export const KEEP = { dev: 10, nightly: 10, stable: Infinity };

const USAGE = `Usage: node tools/release/console-update.mjs <command>
  describe --app <signed app> --zip <archive> --output <new directory>            (private key in CONSOLE_UPDATE_KEY)
  promote --from <directory> --track nightly|stable --output <new directory>      (private key in CONSOLE_UPDATE_KEY)
  next --track nightly|stable [--build <number> | --earlier-day] --repository <owner/name> [--github-output <file>]   (token in GITHUB_TOKEN)
  publish --assets <directory> --repository <owner/name>                          (token in GITHUB_TOKEN)
  environment --name <environment> --repository <owner/name> [--approval]         (token in GITHUB_TOKEN)
  new-keys --repository <owner/name>
The public keys are read from ${[...new Set(Object.values(TRACKS))].join(' and ')}.`;

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const json = (value) => Buffer.from(`${JSON.stringify(value, null, 2)}\n`);
export const tagOf = (track, build) => `console-${track}-${build}`;
const checkTrack = (track) => {
  if (!Object.hasOwn(TRACKS, track ?? '')) {
    throw new Error(`Unknown track ${track}. Use ${Object.keys(TRACKS).join(', ')}.`);
  }
  return track;
};

/** The raw 32 bytes of a public key, base64, as the Console compiles them in. */
export const publicText = (key) =>
  Buffer.from(createPublicKey(key).export({ format: 'jwk' }).x, 'base64url').toString('base64');

function privateKey(pem) {
  if (!pem) {
    throw new Error('CONSOLE_UPDATE_KEY is empty. Add the key to the signing environment.');
  }
  let key;
  // The error of a bad key can quote it.
  try {
    key = createPrivateKey(pem);
  } catch {
    throw new Error('CONSOLE_UPDATE_KEY is not a private key in PEM form.');
  }
  if (key.asymmetricKeyType !== 'ed25519') {
    throw new Error(`CONSOLE_UPDATE_KEY is an ${key.asymmetricKeyType} key, not Ed25519.`);
  }
  return key;
}

/** The public keys that count for a track. Several, separated by commas, let builds move to a new key. */
export function publicKeys(track, env = process.env) {
  const name = TRACKS[checkTrack(track)];
  const keys = (env[name] ?? '').split(',').filter(Boolean);
  if (keys.length === 0) {
    throw new Error(`${name} is empty. Add the public key to the signing environment.`);
  }
  for (const key of keys) {
    if (
      Buffer.from(key, 'base64').length !== 32 ||
      Buffer.from(key, 'base64').toString('base64') !== key
    ) {
      throw new Error(`${name} holds something that is not an Ed25519 public key.`);
    }
  }
  return keys;
}

export function checkManifest(manifest) {
  const keys = Object.keys(manifest).join();
  if (
    keys !== 'format,product,target,track,version,build,commit,minimum_system,archive' ||
    Object.keys(manifest.archive).join() !== 'name,sha256,size'
  ) {
    throw new Error(`${MANIFEST} has unexpected fields.`);
  }
  if (manifest.format !== 1 || manifest.product !== EXECUTABLE || manifest.target !== TARGET) {
    throw new Error(`${MANIFEST} is not for ${EXECUTABLE} on ${TARGET}.`);
  }
  checkTrack(manifest.track);
  if (parseVersion(manifest.version).rc !== undefined) {
    throw new Error(`${MANIFEST} has version ${manifest.version}.`);
  }
  if (
    !Number.isSafeInteger(manifest.build) ||
    manifest.build < 1 ||
    !/^[0-9a-f]{40}$/.test(manifest.commit)
  ) {
    throw new Error(`${MANIFEST} names no build or commit.`);
  }
  if (manifest.archive.name !== zipName(manifest)) {
    throw new Error(`${MANIFEST} names the archive ${manifest.archive.name}.`);
  }
  if (
    !/^[0-9a-f]{64}$/.test(manifest.archive.sha256) ||
    !Number.isSafeInteger(manifest.archive.size) ||
    // oxlint-disable-next-line unicorn/explicit-length-check -- The manifest is input, so the size can be negative.
    manifest.archive.size < 1
  ) {
    throw new Error(`${MANIFEST} has no digest or size.`);
  }
  return manifest;
}

export function signManifest(manifest, pem, keys) {
  checkManifest(manifest);
  const key = privateKey(pem);
  const own = publicText(key);
  // A build signed with a key that no Console trusts would reach nobody.
  if (!keys.includes(own)) {
    throw new Error(
      `The private key does not belong to ${TRACKS[manifest.track]}, so no Console would accept the ${manifest.track} build.`,
    );
  }
  const bytes = json(manifest);
  return {
    [MANIFEST]: bytes,
    [SIGNATURE]: Buffer.from(
      `${sign(null, Buffer.concat([Buffer.from(CONTEXT), bytes]), key).toString('base64')}\n`,
    ),
  };
}

/** Reads a directory with a build and refuses one whose signature or archive does not match. */
export function readBuild(directory, env = process.env) {
  const bytes = readFileSync(join(directory, MANIFEST));
  const manifest = checkManifest(JSON.parse(bytes));
  const signature = Buffer.from(
    readFileSync(join(directory, SIGNATURE), 'latin1').trim(),
    'base64',
  );
  const signed = publicKeys(manifest.track, env).some((key) =>
    verify(
      null,
      Buffer.concat([Buffer.from(CONTEXT), bytes]),
      createPublicKey({
        format: 'jwk',
        key: { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(key, 'base64').toString('base64url') },
      }),
      signature,
    ),
  );
  if (!signed) {
    throw new Error(`${MANIFEST} is not signed with the key of the ${manifest.track} track.`);
  }
  const archive = readFileSync(join(directory, manifest.archive.name));
  if (archive.length !== manifest.archive.size || sha256(archive) !== manifest.archive.sha256) {
    throw new Error(`${manifest.archive.name} does not match ${MANIFEST}.`);
  }
  return manifest;
}

function write(output, zip, files) {
  mkdirSync(output);
  copyFileSync(zip.path, join(output, zip.name));
  for (const [name, bytes] of Object.entries(files)) {
    writeFileSync(join(output, name), bytes, { flag: 'wx' });
  }
}

/** Describes and signs a freshly notarised app as a dev build. The key is at hand here, so nothing of the app runs. */
export function describe({ app, zip, output, env = process.env, check = checkApp }) {
  const build = check(app, { signature: 'developer-id', run: false });
  const executable = readFileSync(join(app, 'Contents/MacOS', EXECUTABLE));
  // A Console without the keys could never update again.
  for (const key of new Set([...publicKeys('dev', env), ...publicKeys('stable', env)])) {
    if (!executable.includes(key)) {
      throw new Error('The app was built without the current update keys.');
    }
  }
  const bytes = readFileSync(zip);
  const manifest = {
    format: 1,
    product: EXECUTABLE,
    target: TARGET,
    track: 'dev',
    ...build,
    minimum_system: TARGETS[TARGET].macos,
    archive: { name: zipName(build), sha256: sha256(bytes), size: bytes.length },
  };
  write(
    output,
    { path: zip, name: manifest.archive.name },
    signManifest(manifest, env.CONSOLE_UPDATE_KEY, publicKeys('dev', env)),
  );
  return manifest;
}

/** Signs the build in `from` for the next track, without changing its archive. */
export function promote({ from, track, output, env = process.env }) {
  const source = readBuild(from, env);
  if (SOURCES[checkTrack(track)] !== source.track) {
    throw new Error(
      `A ${track} build comes from ${SOURCES[track] ?? 'a merge'}, not from ${source.track}.`,
    );
  }
  const manifest = { ...source, track };
  write(
    output,
    { path: join(from, source.archive.name), name: source.archive.name },
    signManifest(manifest, env.CONSOLE_UPDATE_KEY, publicKeys(track, env)),
  );
  return manifest;
}

/** The published builds of a track, newest first. */
async function published(destination, track) {
  const tag = new RegExp(`^console-${track}-([1-9]\\d*)$`);
  return (await destination.list())
    .filter((release) => release.state === 'published' && tag.test(release.tag))
    .map((release) => ({ ...release, build: Number(tag.exec(release.tag)[1]) }))
    .toSorted((a, b) => b.build - a.build);
}

/**
 * The build that `track` should take now, or null when it has it already.
 * `before` leaves out builds from that time on.
 */
export async function next({ destination, track, build, before = Infinity }) {
  const source = SOURCES[checkTrack(track)];
  if (!source) {
    throw new Error(`A ${track} build comes from a merge.`);
  }
  const available = await published(destination, source);
  const found =
    build === undefined
      ? available.find((item) => before === Infinity || item.published < before)
      : available.find((item) => item.build === build);
  if (!found) {
    if (build === undefined) {
      return null;
    }
    throw new Error(`There is no ${source} build ${build} to promote.`);
  }
  const newest = (await published(destination, track))[0];
  // Without a named build an older one only means that the track is ahead.
  if (
    newest &&
    (newest.build === found.build || (build === undefined && newest.build > found.build))
  ) {
    return null;
  }
  if (newest && newest.build > found.build) {
    throw new Error(
      `The ${track} track already has build ${newest.build}, which is newer than ${found.build}. A Console refuses an older build.`,
    );
  }
  return { build: found.build, tag: found.tag };
}

/**
 * Publishes a verified build as a release of its own, and then removes the
 * track's oldest ones. The tag is made at the head of the default branch: GitHub
 * lets a workflow's token make no release at a commit whose workflows differ
 * from it. The signed description and the notes name the commit of the build.
 */
export async function publish({ assets, destination, env = process.env, keep = KEEP }) {
  const manifest = readBuild(assets, env);
  const { track, version, build, commit } = manifest;
  const tag = tagOf(track, build);
  const names = [manifest.archive.name, SIGNATURE, MANIFEST];
  const expected = new Map(names.map((name) => [name, sha256(readFileSync(join(assets, name)))]));
  let release = await destination.find(tag);
  if (release.state === 'published') {
    checkAssets(release.assets, expected);
  } else {
    // A run that is started again can hold a build that others have passed.
    const newest = (await published(destination, track))[0];
    if (newest?.build > build) {
      throw new Error(
        `The ${track} track already has build ${newest.build}, which is newer than ${build}.`,
      );
    }
    if (release.state === 'absent') {
      release = await destination.createDraft(tag, {
        name: `Canaveral Console ${version} (${track} build ${build})`,
        body: `Canaveral Console for Macs with Apple silicon and macOS ${manifest.minimum_system} or later.\n\nDownload \`${manifest.archive.name}\`, open it and move Canaveral Console to Applications. The Console finds later builds of its track itself.\n\nBuilt from ${commit}.\n`,
        prerelease: track !== 'stable',
      });
    }
    for (const name of names) {
      await destination.upload(release, { name, bytes: readFileSync(join(assets, name)) });
    }
    await destination.publish(release, expected);
  }
  const removed = (await published(destination, track)).slice(keep[track]);
  for (const old of removed) {
    await destination.remove(old);
  }
  return { tag, removed: removed.map((old) => old.tag) };
}

/**
 * Refuses a signing environment that a branch other than `main` could use, or
 * one without a person's approval where that is needed. GitHub makes a missing
 * environment, without any protection, for the first job that names it.
 */
export async function checkEnvironment({ name, approval = false, get }) {
  const environment = await get(`/environments/${encodeURIComponent(name)}`);
  if (!environment) {
    throw new Error(`There is no ${name} environment. Create it, and limit it to main.`);
  }
  const branches = environment.deployment_branch_policy?.custom_branch_policies
    ? (
        await get(`/environments/${encodeURIComponent(name)}/deployment-branch-policies`)
      ).branch_policies.map((policy) => `${policy.type ?? 'branch'} ${policy.name}`)
    : [];
  if (branches.join() !== 'branch main') {
    throw new Error(
      `The ${name} environment is not limited to main, so another branch could reach its keys.`,
    );
  }
  const reviewers =
    environment.protection_rules?.find((rule) => rule.type === 'required_reviewers')?.reviewers ??
    [];
  if (approval && reviewers.length === 0) {
    throw new Error(
      `The ${name} environment needs a required reviewer: a stable build waits for the owner.`,
    );
  }
}

/**
 * For the owner, once: makes both key pairs and hands the private halves to
 * GitHub, which never shows them again. Nothing private is written or printed.
 */
export function newKeys({ repository, run }) {
  const places = ['console-signing', 'release-signing'];
  const names = [...new Set(Object.values(TRACKS))];
  // GitHub makes a missing environment, without protection, when a value is set.
  for (const name of places) {
    run('gh', ['api', `repos/${repository}/environments/${name}`]);
  }
  // A Console that is out there trusts the old keys only, also when a variable got lost.
  const tags = JSON.parse(
    run('gh', ['api', `repos/${repository}/git/matching-refs/tags/console-`]),
  );
  if (tags.length > 0) {
    throw new Error(
      'Builds of the Console are published already, and new keys would strand every installed one. If a variable is lost, set it to the old public key again: the published apps contain it.',
    );
  }
  const existing = new Set(
    JSON.parse(
      run('gh', [
        'variable',
        'list',
        '--repo',
        repository,
        '--env',
        'console-signing',
        '--json',
        'name',
      ]),
    ).map((item) => item.name),
  );
  // The variables of console-signing go last, so both are there only after a run that finished.
  if (names.every((name) => existing.has(name))) {
    throw new Error(
      'console-signing has both update keys already. Replacing them would strand every installed Console. If no build was published with them, delete the two variables there and run this again.',
    );
  }
  const set = (kind, name, environment, value) =>
    run('gh', [kind, 'set', name, '--repo', repository, '--env', environment], value);
  const keys = [
    ['PREVIEW', 'console-signing'],
    ['STABLE', 'release-signing'],
  ].map(([kind, environment]) => {
    const { privateKey: key } = generateKeyPairSync('ed25519');
    set(
      'secret',
      `CONSOLE_${kind}_UPDATE_KEY`,
      environment,
      key.export({ type: 'pkcs8', format: 'pem' }),
    );
    return [`CONSOLE_${kind}_UPDATE_PUBLIC_KEY`, publicText(key)];
  });
  // The build reads both public keys from console-signing; promotion to stable reads them from release-signing.
  for (const place of places.toReversed()) {
    for (const [name, text] of keys) {
      set('variable', name, place, text);
    }
  }
  return keys.map(([name, text]) => `${name}=${text}`).join('\n');
}

function options(args, required, optional = []) {
  const { values } = parseArgs({
    args,
    options: Object.fromEntries(
      [...required, ...optional].map((name) => [name, { type: 'string' }]),
    ),
  });
  for (const name of required) {
    if (!values[name]) {
      throw new Error(`Missing --${name}.\n${USAGE}`);
    }
  }
  return values;
}
const github = (repository) =>
  new GitHubDestination({ repository, token: process.env.GITHUB_TOKEN, latest: false });

const commands = {
  describe(args) {
    const { app, zip, output } = options(args, ['app', 'zip', 'output']);
    const { version, build } = describe({
      app: resolve(app),
      zip: resolve(zip),
      output: resolve(output),
    });
    return `Signed dev build ${build} of version ${version}.`;
  },
  promote(args) {
    const {
      from,
      track,
      output,
      'github-output': facts,
    } = options(args, ['from', 'track', 'output'], ['github-output']);
    const { build, commit } = promote({ from: resolve(from), track, output: resolve(output) });
    if (facts) {
      writeFileSync(facts, `commit=${commit}\n`, { flag: 'a' });
    }
    return `Signed build ${build} for the ${track} track.`;
  },
  async next(args) {
    const earlier = args.includes('--earlier-day');
    const values = options(
      args.filter((arg) => arg !== '--earlier-day'),
      ['track', 'repository'],
      ['build', 'github-output'],
    );
    if (values.build && !/^[1-9]\d*$/.test(values.build)) {
      throw new Error(`${values.build} is not a build number.`);
    }
    const found = await next({
      destination: github(values.repository),
      track: values.track,
      build: values.build ? Number(values.build) : undefined,
      before: earlier ? new Date().setUTCHours(0, 0, 0, 0) : undefined,
    });
    if (values['github-output']) {
      writeFileSync(values['github-output'], `tag=${found?.tag ?? ''}\n`, { flag: 'a' });
    }
    return found
      ? `The ${values.track} track takes build ${found.build}.`
      : `The ${values.track} track is up to date.`;
  },
  async publish(args) {
    const { assets, repository } = options(args, ['assets', 'repository']);
    const { tag, removed } = await publish({
      assets: resolve(assets),
      destination: github(repository),
    });
    return [`Published ${tag}.`, ...removed.map((old) => `Removed ${old}.`)].join('\n');
  },
  async environment(args) {
    const { values } = parseArgs({
      args,
      options: {
        name: { type: 'string' },
        repository: { type: 'string' },
        approval: { type: 'boolean' },
      },
    });
    if (!values.name || !values.repository) {
      throw new Error(USAGE);
    }
    await checkEnvironment({
      name: values.name,
      approval: values.approval,
      async get(path) {
        const response = await fetch(`https://api.github.com/repos/${values.repository}${path}`, {
          headers: {
            accept: 'application/vnd.github+json',
            authorization: `Bearer ${process.env.GITHUB_TOKEN}`,
            'user-agent': 'canaveral-release',
          },
        });
        if (response.status === 404) {
          return null;
        }
        if (!response.ok) {
          throw new Error(`GitHub answered ${path} with ${response.status}.`);
        }
        return response.json();
      },
    });
    return `Only main reaches ${values.name}${values.approval ? ', after approval' : ''}.`;
  },
  'new-keys'(args) {
    const { repository } = options(args, ['repository']);
    return newKeys({
      repository,
      run(command, parameters, input) {
        const result = spawnSync(command, parameters, {
          input,
          encoding: 'utf8',
          stdio: ['pipe', 'pipe', 'inherit'],
        });
        if (result.error) {
          throw result.error;
        }
        if (result.status !== 0) {
          throw new Error(`${command} ${parameters.slice(0, 3).join(' ')} failed.`);
        }
        return result.stdout;
      },
    });
  },
};

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [command, ...args] = process.argv.slice(2);
  try {
    if (!Object.hasOwn(commands, command ?? '')) {
      throw new Error(USAGE);
    }
    console.log(await commands[command](args));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
