import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { ENTRY, requireConsole, stateDirectory } from './accounts.mjs';
import { command, ConsoleError, TrialError, until } from './desktop.mjs';

const packageName = 'canaveral-console';
const startScreen = 'Connect to a cluster';
const packageIn = directory => {
  const files = readdirSync(directory).filter(name => /^canaveral-console_.*\.deb$/.test(name));
  if (files.length !== 1) throw new TrialError('Expected exactly one Console Debian package');
  return join(directory, files[0]);
};

function install(file) {
  command('sudo', ['-n', 'apt-get', '-qq', 'install', '-y', '--no-install-recommends', file], { timeout: 180_000 });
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

export async function packageTrial(desk, check) {
  const packages = process.env.CVL_DESK_PACKAGES;
  const previous = packageIn(join(packages, 'previous'));
  const current = packageIn(join(packages, 'current'));
  command('dpkg', ['--compare-versions', version(previous), 'lt', version(current)]);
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

  let sessionRemains;
  await check('302-6', async () => {
    if (existsSync('/usr/bin/canaveral-console')) purge();
    install(previous);
    const settings = join(stateDirectory(desk), 'console-text-size');
    await startFromApplications(desk);
    await desk.key('ctrl+equal');
    const chosen = await until('The old Console did not save its text size', () => {
      if (!existsSync(settings)) return false;
      const value = Number(readFileSync(settings, 'utf8').trim());
      return value > 100 && value;
    });
    await desk.close();
    sessionRemains = seedOfflineSignIn(desk);

    install(current);
    requireConsole(installedVersion() === version(current), 'The current Debian package did not replace the preceding package');
    await desk.launch(true);
    await desk.waitFor(/Offline trial|offline-trial|Could not reach|cannot reach/i);
    await desk.close();
    requireConsole(sessionRemains() && Number(readFileSync(settings, 'utf8').trim()) === chosen,
      'The upgrade changed the saved text size or CLI session file');
    return {
      status: 'not run',
      reason: 'Installed and launched two real package revisions and preserved the settings and an inert CLI session. Live sign-in preservation requires a cluster.',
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
    if (!sessionRemains) return { status: 'not run', reason: 'The CLI session fixture was not written' };
    purge();
    requireConsole(!existsSync('/usr/bin/canaveral-console') && !existsSync(ENTRY) && sessionRemains(),
      'Package removal left its executable or menu entry, or changed CLI state');
    return { status: 'passed', reason: 'Purging the package removed its files and preserved the offline CLI session file' };
  });
}
