import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { cli, connect, credentials, ENTRY, OWNER, requireConsole, sharedSession, signIn, stateDirectory } from './accounts.mjs';
import { command, ConsoleError, TrialError, until } from './desktop.mjs';

const packageName = 'canaveral-console';
const startScreen = 'Connect to a cluster';
const upgradePlace = 'Projects';
const previousProjectsShortcut = 'ctrl+2';
const upgradeProject = 'Trial Project';
const packageIn = directory => {
  const files = readdirSync(directory).filter(name => /^canaveral-console_.*\.deb$/.test(name));
  if (files.length !== 1) throw new TrialError('Expected exactly one Console Debian package');
  return join(directory, files[0]);
};

function install(file, { downgrade = false } = {}) {
  const options = downgrade ? ['--allow-downgrades'] : [];
  command('sudo', ['-n', 'apt-get', '-qq', 'install', '-y', '--no-install-recommends', ...options, file], { timeout: 180_000 });
}

function purge() {
  command('sudo', ['-n', 'apt-get', '-qq', 'purge', '-y', packageName], { timeout: 120_000 });
}

function version(file) {
  return command('dpkg-deb', ['-f', file, 'Version']);
}

function installedVersion() {
  return command('dpkg-query', ['-W', '-f=${Version}', packageName]);
}

async function startFromApplications(desk) {
  command('desktop-file-validate', [ENTRY]);
  await desk.launch(true);
  await desk.waitFor(startScreen, /button/);
}

function seedOfflineSignIn(desk) {
  // A package-only runner has no API to issue a live session. Use the same
  // on-disk shape, an unreachable origin and a value that grants no access.
  const profile = join(stateDirectory(desk), 'profiles', 'offline-trial');
  const origin = 'http://127.0.0.1:29999';
  mkdirSync(profile, { recursive: true, mode: 0o700 });
  const session = join(profile, 'session.json');
  const contents = JSON.stringify({ origin, token: 'inert-offline-package-trial' }) + '\n';
  writeFileSync(join(profile, 'profile.json'), JSON.stringify({
    version: 1, name: 'offline-trial', origin, account: '04000000-0000-4000-8000-000000000001',
  }), { mode: 0o600 });
  writeFileSync(session, contents, { mode: 0o600 });
  return () => existsSync(session) && readFileSync(session, 'utf8') === contents && (statSync(session).mode & 0o077) === 0;
}

function packagesForUpgrade() {
  const packages = process.env.CVL_DESK_PACKAGES;
  const previous = packageIn(join(packages, 'previous'));
  const current = packageIn(join(packages, 'current'));
  command('dpkg', ['--compare-versions', version(previous), 'lt', version(current)]);
  return { previous, current };
}

export function installCompatibilityPackage() {
  const file = packageIn(join(process.env.CVL_DESK_PACKAGES, 'compat'));
  command('dpkg', ['--compare-versions', version(file), 'ne', installedVersion()]);
  install(file, { downgrade: true });
  if (installedVersion() !== version(file)) throw new TrialError('The requested Console package did not install');
}

export async function upgrade(desk, check) {
  await check('302-6', async () => {
    const { previous, current } = packagesForUpgrade();
    const cluster = credentials();
    if (existsSync('/usr/bin/canaveral-console')) throw new TrialError('The upgrade runner already had the Console installed');
    install(previous);
    if (installedVersion() !== version(previous)) throw new TrialError('The previous Debian package did not install');
    await startFromApplications(desk);
    await connect(desk, cluster);
    const account = cluster.read('account');
    await signIn(desk, account, cluster.read('password'), OWNER);
    const profile = sharedSession(desk);
    const whoami = () => cli(desk, '--profile', profile, 'whoami')?.account?.id;
    requireConsole(whoami() === account, 'The previous Console sign-in was not usable from the CLI');
    await desk.close();
    await desk.launch();
    await desk.key(previousProjectsShortcut);
    await desk.waitFor(upgradePlace, /landmark/);
    await desk.waitFor(new RegExp(upgradeProject));

    const sizeFile = join(stateDirectory(desk), 'console-text-size');
    const sizeIs = value => existsSync(sizeFile) && Number(readFileSync(sizeFile, 'utf8').trim()) === value;
    await desk.key('ctrl+equal');
    await until('The previous Console did not save the selected 110% text size', () => sizeIs(110));
    await desk.close();

    install(current);
    if (installedVersion() !== version(current)) throw new TrialError('The current Debian package did not replace the previous package');
    await desk.launch(true);
    await desk.waitFor(upgradePlace, /landmark/);
    await desk.waitFor(new RegExp(upgradeProject));
    requireConsole(whoami() === account && sharedSession(desk) === profile,
      'The upgrade did not retain the real shared sign-in');
    requireConsole(sizeIs(110), 'The upgrade changed the saved text size');
    // The next step confirms that the new process loaded 110% before restoring it.
    await desk.key('ctrl+equal');
    await until('The upgraded Console did not step from 110% to 125%', () => sizeIs(125));
    await desk.key('ctrl+minus');
    await until('The upgraded Console did not restore 110% text size', () => sizeIs(110));
    return {
      status: 'passed',
      picture: await desk.capture('live-upgrade', upgradePlace),
      reason: 'Installed two real Debian versions, upgraded in place and reopened the same project list, using the same account in Console and CLI and the saved 110% text size.',
    };
  });
}

export async function packageTrial(desk, check) {
  const current = packageIn(join(process.env.CVL_DESK_PACKAGES, 'current'));
  if (existsSync('/usr/bin/canaveral-console') || existsSync(ENTRY)) {
    throw new TrialError('The package runner already had the Console installed');
  }

  let picture = null;
  await check('302-2', async () => {
    install(current);
    await startFromApplications(desk);
    picture = await desk.capture('desktop-entry', startScreen);
    return {
      status: 'passed', picture,
      reason: 'Installed a real Debian package on a clean runner and opened its desktop entry through GIO.',
    };
  });

  if (desk.app) await desk.close();

  await check('302-5', async () => {
    if (!existsSync('/usr/bin/canaveral-console') || installedVersion() !== version(current)) install(current);
    if (readdirSync('/dev').some(name => /^nvidia\d+$/.test(name)) ||
      (existsSync('/dev/dri') && readdirSync('/dev/dri').some(name => /^renderD/.test(name)))) {
      throw new TrialError('The runner exposes a hardware render device');
    }
    await desk.launch(true);
    let graphicsPicture = picture;
    if (await desk.has(startScreen)) graphicsPicture = await desk.capture('software-rendering', startScreen);
    await desk.close();

    const log = 'missing-driver.log';
    const missing = join(desk.work, 'no-vulkan-driver.json');
    const process = desk.start('/usr/bin/canaveral-console', [], {
      ...desk.env, VK_DRIVER_FILES: missing, VK_ICD_FILENAMES: missing,
      // Without Vulkan, the window opens through OpenGL.
      __EGL_VENDOR_LIBRARY_FILENAMES: missing, __EGL_VENDOR_LIBRARY_DIRS: missing,
      LIBGL_DRIVERS_PATH: missing, GBM_BACKENDS_PATH: missing,
    }, log);
    const explained = () => /found no graphics driver that works/i.test(readFileSync(join(desk.work, log), 'utf8'));
    try {
      await until('It did not explain the missing driver', () => explained() || process.exitCode !== null);
    } catch (error) {
      throw new ConsoleError(`${error.message}. It is still running.`);
    } finally { process.kill(); }
    if (!explained()) throw new ConsoleError(`It did not explain the missing driver. It ended with ${process.exitCode}.`);
    return {
      status: 'passed', picture: graphicsPicture,
      reason: 'The installed window opened with software rendering. With every graphics driver hidden it explained how to install a working driver.',
    };
  });

  await check('linux-removal', async () => {
    const sessionRemains = seedOfflineSignIn(desk);
    purge();
    requireConsole(!existsSync('/usr/bin/canaveral-console') && !existsSync(ENTRY) && sessionRemains(),
      'Package removal left its executable or menu entry, or changed CLI state');
    return { status: 'passed', reason: 'Purging the package removed its files and preserved the offline CLI session file' };
  });
}
