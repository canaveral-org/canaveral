import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { createPrivateKey, X509Certificate } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

// Real certificates. The stand-in for gpg writes a new number for each key.
function workshop(t) {
  const dir = mkdtempSync(join(tmpdir(), 'signing-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, 'gpgconf'), '#!/bin/sh\n', { mode: 0o755 });
  writeFileSync(
    join(dir, 'gpg'),
    `#!/bin/sh
case "$*" in
  *--quick-gen-key*) n=$(($(cat "\${0%/*}/count" 2>/dev/null || echo 0) + 1)); echo $n > "\${0%/*}/count" ;;
  *--detach-sign*) echo "signed with $(cat "$GNUPGHOME/key")" > SHA256SUMS.gpg ;;
  *--import*) cp "$4" "$GNUPGHOME/key" ;;
  *) echo "key $(cat "\${0%/*}/count")" ;;
esac
`,
    { mode: 0o755 },
  );
  const run = (script, ...args) =>
    spawnSync('sh', [fileURLToPath(new URL(script, import.meta.url)), ...args], {
      cwd: dir,
      encoding: 'utf8',
      env: { ...process.env, PATH: `${dir}:${process.env.PATH}` },
    });
  const make = (...args) => {
    const { status, stderr } = run('make-keys.sh', ...args);
    assert.equal(status, 0, stderr);
  };
  const read = (name) => readFileSync(join(dir, name), 'utf8');
  return { dir, run, make, read };
}

test('a set of keys keeps what must stay offline apart, and a replaced key gets a new folder', (t) => {
  const { dir, run, make, read } = workshop(t);
  make('make', 'keys');
  const tracks = 'keys/image/usr/lib/canaveral-os/tracks';
  const trust = () =>
    Object.fromEntries(
      ['dev', 'nightly', 'stable'].map((track) => [
        track,
        [
          read(`${tracks}/${track}/folder`).trim(),
          read(`${tracks}/${track}/keys.gpg`).trim().replaceAll('\n', ', '),
        ],
      ]),
    );
  // The spare key is the first one, dev the second and stable the third.
  assert.deepEqual(trust(), {
    dev: ['dev-1', 'key 2, key 1'],
    nightly: ['nightly-1', 'key 2, key 1'],
    stable: ['stable-1', 'key 3, key 1'],
  });
  assert.deepEqual(readdirSync(join(dir, 'keys/offline')).toSorted(), [
    'boot-root.crt',
    'boot-root.key',
    'list-spare.gpg',
    'list-spare.key',
  ]);
  assert.equal(statSync(join(dir, 'keys/boot.key')).mode & 0o077, 0);
  assert.equal(
    execFileSync('grep', ['-rlE', 'PRIVATE', join(dir, 'keys')], { encoding: 'utf8' }).includes(
      '/image/',
    ),
    false,
  );
  const root = new X509Certificate(read('keys/offline/boot-root.crt'));
  const boot = () => new X509Certificate(read('keys/boot.crt'));
  assert.deepEqual([root.ca, boot().ca, boot().verify(root.publicKey)], [true, false, true]);

  const before = [
    boot().fingerprint256,
    readFileSync(join(dir, 'keys/image/efi/loader/keys/auto/db.auth'), 'hex'),
  ];
  make('replace', 'boot', 'keys');
  assert.notEqual(boot().fingerprint256, before[0]);
  assert.equal(boot().verify(root.publicKey), true);
  // The firmware of a machine trusts the root, so it notices nothing.
  assert.equal(
    readFileSync(join(dir, 'keys/image/efi/loader/keys/auto/db.auth'), 'hex'),
    before[1],
  );
  const old = read('keys/list-dev.key');
  make('replace', 'dev', 'keys');
  assert.deepEqual(trust(), {
    dev: ['dev-2', 'key 4, key 1'],
    nightly: ['nightly-2', 'key 4, key 1'],
    stable: ['stable-1', 'key 3, key 1'],
  });
  make('replace', 'stable', 'keys');
  assert.deepEqual(trust().stable, ['stable-2', 'key 5, key 1']);
  // The old key stays. The spare key signs the last list of its folder.
  assert.equal(read('keys/list-dev-1.key'), old);
  assert.notEqual(read('keys/list-dev.key'), old);

  assert.notEqual(run('make-keys.sh', 'make', 'keys').status, 0);
  for (const args of [
    [],
    ['make'],
    ['replace', 'keys'],
    ['replace', 'root', 'keys'],
    ['make', 'a', 'b'],
  ]) {
    assert.equal(run('make-keys.sh', ...args).status, 2, args.join(' '));
  }
});

test('a builder without keys gets new ones from the root key, and machines still trust the start', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'signing-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const run = (input, ...args) =>
    spawnSync('sh', [fileURLToPath(new URL('make-keys.sh', import.meta.url)), ...args], {
      cwd: dir,
      encoding: 'utf8',
      input,
    });
  const at = (...names) => join(dir, ...names);
  const keysOf = (file) =>
    execFileSync('gpg', ['--homedir', dir, '--batch', '--with-colons', '--show-keys', file], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    })
      .split('\n')
      .filter((line) => line.startsWith('fpr:'))
      .map((line) => line.split(':')[9]);
  for (const set of ['old', 'other']) {
    assert.equal(run('', 'make', set).status, 0);
  }
  const tracks = 'image/usr/lib/canaveral-os/tracks';
  const root = readFileSync(at('old/offline/boot-root.key'), 'utf8');
  for (const wrong of [
    '',
    'no key',
    readFileSync(at('other/offline/boot-root.key'), 'utf8'),
    readFileSync(at('old/boot.key'), 'utf8'),
  ]) {
    const { status, stderr } = run(wrong, 'renew', 'old', 'new');
    assert.equal(status, 1);
    assert.match(stderr, /not the boot-root\.key that machines trust/);
    assert.equal(existsSync(at('new')), false);
  }
  // A step that fails halfway leaves nothing, neither a key nor a folder in the way.
  mkdirSync(at('bin'));
  writeFileSync(
    at('bin/gpg'),
    `#!/bin/sh\ncase "$*" in *--quick-gen-key*stable*) exit 1 ;; esac\nPATH=\${PATH#*:} exec gpg "$@"\n`,
    { mode: 0o755 },
  );
  const names = readdirSync(dir).toSorted();
  const half = spawnSync(
    'sh',
    [fileURLToPath(new URL('make-keys.sh', import.meta.url)), 'renew', 'old', 'new'],
    {
      cwd: dir,
      encoding: 'utf8',
      input: root,
      env: { ...process.env, PATH: `${at('bin')}:${process.env.PATH}` },
    },
  );
  assert.notEqual(half.status, 0);
  assert.deepEqual(readdirSync(dir).toSorted(), names);
  // A folder that appears while the command runs is not touched. gpg exports the spare key just before.
  writeFileSync(
    at('bin/gpg'),
    `#!/bin/sh\ncase "$*" in *--delete-keys*) mkdir new; echo mine > new/file ;; esac\nPATH=\${PATH#*:} exec gpg "$@"\n`,
    { mode: 0o755 },
  );
  const late = spawnSync(
    'sh',
    [fileURLToPath(new URL('make-keys.sh', import.meta.url)), 'renew', 'old', 'new'],
    {
      cwd: dir,
      encoding: 'utf8',
      input: root,
      env: { ...process.env, PATH: `${at('bin')}:${process.env.PATH}` },
    },
  );
  assert.notEqual(late.status, 0);
  assert.deepEqual(readdirSync(at('new')), ['file']);
  rmSync(at('new'), { recursive: true });
  assert.deepEqual(readdirSync(dir).toSorted(), names);
  // As a password manager can give it.
  const { status, stderr } = run(root.trimEnd().replaceAll('\n', '\r\n'), 'renew', 'old', 'new');
  assert.equal(status, 0, stderr);
  assert.deepEqual(readdirSync(at('new')).toSorted(), [
    'boot.crt',
    'boot.key',
    'image',
    'list-dev.gpg',
    'list-dev.key',
    'list-stable.gpg',
    'list-stable.key',
  ]);
  const [certificate, before] = ['new', 'old'].map(
    (set) => new X509Certificate(readFileSync(at(set, 'boot.crt'))),
  );
  assert.equal(
    certificate.verify(
      new X509Certificate(readFileSync(at('old/offline/boot-root.crt'))).publicKey,
    ),
    true,
  );
  assert.notEqual(certificate.fingerprint256, before.fingerprint256);
  assert.equal(
    certificate.checkPrivateKey(createPrivateKey(readFileSync(at('new/boot.key')))),
    true,
  );
  for (const name of ['PK', 'KEK', 'db']) {
    const file = `image/efi/loader/keys/auto/${name}.auth`;
    assert.deepEqual(readFileSync(at('new', file)), readFileSync(at('old', file)));
  }
  const [spare] = keysOf(at('old/offline/list-spare.gpg'));
  for (const [track, key] of [
    ['dev', 'dev'],
    ['nightly', 'dev'],
    ['stable', 'stable'],
  ]) {
    const [fresh] = keysOf(at(`new/list-${key}.gpg`));
    assert.deepEqual(keysOf(at('new', tracks, track, 'keys.gpg')), [fresh, spare]);
    assert.equal(keysOf(at('old', tracks, track, 'keys.gpg')).includes(fresh), false);
    assert.equal(readFileSync(at('new', tracks, track, 'folder'), 'utf8'), `${track}-1\n`);
  }
  assert.equal(statSync(at('new/boot.key')).mode & 0o077, 0);
  assert.equal(run(root, 'renew', 'old', 'new').status, 1);
  assert.equal(run(root, 'renew', 'old').status, 2);
});

test('the firmware gets one certificate, in files that this certificate signed', (t) => {
  const { dir, make, read } = workshop(t);
  make('make', 'keys');
  const { raw } = new X509Certificate(read('keys/offline/boot-root.crt'));
  for (const [name, owner] of [
    ['PK', '61dfe48bca93d211aa0d00e098032b8c'],
    ['KEK', '61dfe48bca93d211aa0d00e098032b8c'],
    ['db', 'cbb219d73a3d9645a3bcdad00e67656f'],
  ]) {
    const file = readFileSync(join(dir, `keys/image/efi/loader/keys/auto/${name}.auth`));
    const length = file.readUInt32LE(16);
    const signature = file.subarray(40, 16 + length);
    const content = file.subarray(16 + length);
    assert.equal(content.readUInt32LE(16), content.length);
    assert.deepEqual(content.subarray(44), raw);
    // What the firmware checks. openssl wants to read first what the bytes are.
    writeFileSync(
      join(dir, 'signed'),
      Buffer.concat([
        Buffer.from(name, 'utf16le'),
        Buffer.from(owner, 'hex'),
        Buffer.from([0x27, 0, 0, 0]),
        file.subarray(0, 16),
        content,
      ]),
    );
    const size = (bytes) => {
      const field = Buffer.alloc(2);
      field.writeUInt16BE(bytes);
      return field;
    };
    writeFileSync(
      join(dir, 'signature'),
      Buffer.concat([
        Buffer.from('3082', 'hex'),
        size(signature.length + 15),
        Buffer.from('06092a864886f70d010702a082', 'hex'),
        size(signature.length),
        signature,
      ]),
    );
    const check = spawnSync(
      'openssl',
      [
        'smime',
        '-verify',
        '-binary',
        '-inform',
        'DER',
        '-in',
        'signature',
        '-content',
        'signed',
        '-CAfile',
        'keys/offline/boot-root.crt',
        '-purpose',
        'any',
        '-out',
        'verified',
      ],
      { cwd: dir, encoding: 'utf8' },
    );
    assert.equal(check.status, 0, check.stderr);
  }
});

test('an update list names each file and its last day', (t) => {
  const { dir, run, read } = workshop(t);
  mkdirSync(join(dir, 'dev-1'));
  writeFileSync(join(dir, 'dev-1/b.raw'), 'b');
  writeFileSync(join(dir, 'dev-1/a.efi'), 'a');
  writeFileSync(join(dir, 'key'), 'the dev key');
  for (const date of ['2027-01-31', '2027-02-28']) {
    const { status, stderr } = run('sign-list.sh', 'dev-1', join(dir, 'key'), date);
    assert.equal(status, 0, stderr);
    assert.deepEqual(
      read('dev-1/SHA256SUMS')
        .trimEnd()
        .split('\n')
        .map((line) => line.slice(64)),
      ['  a.efi', '  b.raw', `  expires-${date}`],
    );
    assert.equal(read('dev-1/SHA256SUMS.gpg'), 'signed with the dev key\n');
    assert.deepEqual(readdirSync(join(dir, 'dev-1')).toSorted(), [
      'SHA256SUMS',
      'SHA256SUMS.gpg',
      'a.efi',
      'b.raw',
      `expires-${date}`,
    ]);
  }
  assert.equal(run('sign-list.sh', 'dev-1', 'key', 'tomorrow').status, 2);
});
