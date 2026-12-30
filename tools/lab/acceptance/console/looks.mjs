import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import dbus from 'dbus-next';
import { connect, go, OWNER, signIn, stateDirectory } from './accounts.mjs';
import { command, ConsoleError, TrialError, until } from './desktop.mjs';
import { detailVisitors, listRoutes, openScreen, screenFixture } from './screens.mjs';
import { screens as inventory } from './screens-inventory.mjs';
import { contrastRatio, horizontalOverflow } from './steps.mjs';

const ui = {
  appearance: 'Appearance',
  light: /^Light$/,
  dark: /^Dark$/,
  makeTheme: /^Make a theme$/,
  ownTheme: /^Trial Indigo(?:, selected)?$/,
  name: /^Name$/,
  background: /^Background\b/,
  text: /^Text \(/,
  accent: /^Accent\b/,
  save: /^Save$/,
  longProject: /^Open project Trial catalogue 01\b/,
};
const themeName = 'Trial Indigo';
const windows = [[1280, 800], [720, 480], [2560, 1440]];
const scales = [100, 200];
const scheme = 'org.freedesktop.appearance';

// Expose the runner's desktop preference through the same Settings portal a
// Linux desktop uses. The installed Console reads it over its normal bus.
async function desktopContrast(desk) {
  const { Interface } = dbus.interface;
  let high = false;
  let highReads = 0;
  const value = () => new dbus.Variant('u', Number(high));
  class Settings extends Interface {
    Read(namespace, key) {
      if (namespace === scheme && key === 'contrast') {
        highReads += Number(high);
        return value();
      }
      return new dbus.Variant('u', 0);
    }

    SettingChanged(namespace, key, current) {
      return [namespace, key, current];
    }
  }
  Settings.configureMembers({
    methods: { Read: { inSignature: 'ss', outSignature: 'v' } },
    signals: { SettingChanged: { signature: 'ssv' } },
  });
  const service = new Settings('org.freedesktop.portal.Settings');
  if (await desk.session.requestName('org.freedesktop.portal.Desktop', 4) !== 1) {
    throw new TrialError('The isolated desktop settings bus is already in use');
  }
  desk.session.export('/org/freedesktop/portal/desktop', service);
  return {
    set(enabled) {
      high = enabled;
      service.SettingChanged(scheme, 'contrast', value());
    },
    highWasRead: () => highReads > 0,
  };
}

async function textSize(desk, size) {
  const file = join(stateDirectory(desk), 'console-text-size');
  const chosen = () => existsSync(file) && Number(readFileSync(file, 'utf8').trim());
  if ((chosen() || 100) === size) return;
  if (chosen() > 100) {
    await desk.key('ctrl+0');
    await until('The Console did not restore its 100% text size', () => chosen() === 100, { seconds: 5 });
  }
  if (size === 100) return;
  for (const step of [110, 125, 150, 175, 200]) {
    await desk.key('ctrl+equal');
    await until(`The Console did not select ${step}% text size`, () => chosen() === step, { seconds: 5 });
  }
}

async function appearance(desk, theme, settings) {
  await go(desk, ui.appearance);
  settings.set(theme === 'contrast');
  await desk.press(theme === 'dark' ? ui.dark : ui.light, /button|radio/);
  if (theme === 'custom') {
    await desk.press(ui.makeTheme);
    await desk.fill(ui.name, themeName);
    await desk.fill(ui.background, '#edf0ff');
    await desk.fill(ui.text, '#18204d');
    await desk.fill(ui.accent, '#4638ae');
    await desk.press(ui.save);
    await desk.press(ui.ownTheme);
  }
  if (theme === 'contrast') {
    await desk.close();
    await desk.launch();
    await until('The Console did not read higher contrast from the desktop', settings.highWasRead,
      { seconds: 10, ErrorType: TrialError });
  }
}

function fixtureProjects({ cluster, fixtureCLI }) {
  const org = cluster.read('org');
  for (let idx = 1; idx <= 18; idx++) {
    const number = String(idx).padStart(2, '0');
    const name = `Trial catalogue ${number} long project name for rendering and assistive technology`;
    fixtureCLI('project', '--organisation', org, 'create', name);
  }
}

async function recordView(desk, route, width, height, directory, faults) {
  const title = inventory[route].title;
  const landmark = await desk.waitFor(title, /landmark/);
  const headings = landmark.kids.filter(child => child.name && child.role === 'heading');
  for (const heading of headings) {
    const bounds = await desk.bounds(heading);
    if (horizontalOverflow(bounds, width)) {
      faults.push({ cause: 'console', reason: `${route}: heading extends beyond the window width` });
      break;
    }
  }
  const file = await desk.capture(route.toLowerCase(), title, { directory, windowOnly: true });
  if (!file) return null;
  const path = join(directory, file);
  if (route === 'Projects') {
    const fullName = await desk.waitFor(ui.longProject, /button|link/);
    const bounds = await desk.bounds(fullName);
    if (horizontalOverflow(bounds, width)) {
      faults.push({ cause: 'console', reason: 'Projects: long project action extends beyond the window width' });
    }
    if (bounds?.every(Number.isFinite) && bounds[0] >= 0 && bounds[1] >= 0 &&
        bounds[2] > 4 && bounds[3] > 4 && bounds[0] + bounds[2] <= width && bounds[1] + bounds[3] <= height) {
      const [x, y, w, h] = bounds.map(Math.floor);
      const histogram = command('convert', [path, '-crop', `${w}x${h}+${x}+${y}`, '+repage',
        '-alpha', 'off', '-colors', '8', '-depth', '8', '-format', '%c', 'histogram:info:-']);
      const colors = [...histogram.matchAll(/(\d+):.*#([a-f\d]{6})\b/gi)]
        .map(([, count, color]) => [Number(count), color]).sort((a, b) => b[0] - a[0]);
      if (colors.length > 1) {
        const [pixels, background] = colors[0];
        const maximum = Math.max(...colors.filter(([count]) => count >= pixels / 200)
          .map(([, color]) => contrastRatio(background, color)));
        if (maximum < 4.5) {
          faults.push({ cause: 'trial', reason: 'Projects: the sampled rectangle was below 4.5:1 and needs visual review' });
        }
      }
    }
  }
  return path;
}

function trialFault(error, context) {
  const cause = error instanceof ConsoleError ? 'console' : 'trial';
  const reason = error instanceof ConsoleError || error instanceof TrialError ? error.message : 'Unexpected trial error';
  return { cause, reason: `${context}: ${reason}` };
}

async function contactSheet(desk, tag, visitors, width, height, faults, deadline) {
  const directory = mkdtempSync(join(desk.work, 'appearance-'));
  const images = [];
  try {
    for (const [route, visit] of Object.entries(visitors)) {
      if (performance.now() >= deadline) break;
      try {
        await visit();
        const previous = faults.length;
        const path = await recordView(desk, route, width, height, directory, faults);
        if (!path) continue;
        images.push(path);
        if (previous !== faults.length) {
          copyFileSync(path, join(desk.artifacts, `looks-${tag}-${route.toLowerCase()}-failed.png`));
        }
      } catch (error) {
        faults.push(trialFault(error, `${tag} ${route}`));
        await desk.capture(`looks-${tag}-${route.toLowerCase()}-failed`, undefined, { windowOnly: true }).catch(() => null);
        await desk.key('Escape');
      }
    }
    if (!images.length) return { count: 0, picture: null };
    const picture = `looks-${tag}.png`;
    command('montage', ['-label', '%t', ...images, '-tile', '4x', '-geometry', '300x180+4+4',
      join(desk.artifacts, picture)], { timeout: 60_000 });
    return { count: images.length, picture };
  } finally { rmSync(directory, { recursive: true, force: true }); }
}

export async function looks(desk, check, theme) {
  const installed = screenFixture(desk);
  const { cluster } = installed;
  await connect(desk, cluster);
  await signIn(desk, cluster.read('account'), cluster.read('password'), OWNER);
  await desk.close();
  await desk.launch();
  const settings = await desktopContrast(desk);
  fixtureProjects(installed);
  const visitors = {
    ...Object.fromEntries(listRoutes.map(route => [route, () => openScreen(desk, route)])),
    ...detailVisitors(desk, installed),
  };
  const deadline = performance.now() + 16 * 60_000;
  const faults = [];
  const appearanceFaults = [];
  let sheets = 0;
  let complete = 0;
  let picture = null;
  try {
    await desk.resize(...windows[0]);
    await textSize(desk, 100);
    await appearance(desk, theme, settings);
  } catch (error) {
    const fault = trialFault(error, theme);
    appearanceFaults.push(fault);
    faults.push(fault);
    await desk.capture(`looks-${theme}-failed`).catch(() => null);
    await desk.key('Escape');
  }
  if (!appearanceFaults.length) {
    for (const [width, height] of windows) {
      for (const scale of scales) {
        if (performance.now() >= deadline) break;
        const tag = `${theme}-${width}x${height}-${scale}`;
        try {
          await desk.resize(width, height);
          await textSize(desk, scale);
          const sheet = await contactSheet(desk, tag, visitors, width, height, faults, deadline);
          sheets += Number(Boolean(sheet.picture));
          complete += Number(sheet.count === Object.keys(inventory).length);
          picture ??= sheet.picture;
        } catch (error) {
          faults.push(trialFault(error, tag));
        }
      }
    }
  }
  const reason = `${sheets} of 6 contact sheets and ${complete} complete inventories for ${theme}. Heading bounds and a project action pixel sample were checked where available.`;
  await check('296-5', () => ({
    status: faults.length ? 'failed' : 'not run', cause: faults.some(fault => fault.cause === 'console') ? 'console' : 'trial',
    reason: faults.length ? `${reason} ${faults.length} observations, first: ${faults[0].reason}.`
      : `${reason} Full contrast, truncation and scroll review remains.`, picture,
  }));
  await check('milestone-1', () => ({
    status: appearanceFaults.length ? 'failed' : 'not run',
    cause: appearanceFaults.some(fault => fault.cause === 'console') ? 'console' : 'trial',
    reason: appearanceFaults.length ? `${reason} ${appearanceFaults[0].reason}.`
      : `${reason} The final design and manual review remain.`, picture,
  }));
}
