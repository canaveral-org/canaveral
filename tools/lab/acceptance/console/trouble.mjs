import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { cli, connect, credentials, go, OWNER, PROFILE_TITLE, requireConsole, signIn } from './accounts.mjs';
import { command, until } from './desktop.mjs';
import { flat } from './privacy.mjs';
import { detailVisitors, listRoutes, openScreen, screenFixture } from './screens.mjs';
import { screens as inventory } from './screens-inventory.mjs';
import { outageObservation, troubleControls as ui } from './trouble-inventory.mjs';

const state = words => new RegExp(`^Cluster connection, ${PROFILE_TITLE}, ${words}$`);
// The Console reads every 15 seconds and waits longer after a failure.
const NOTICES = { seconds: 45 };
const RECOVERS = { seconds: 100 };

function guest(...args) {
  const [control] = process.env.CVL_NODES.split(' ');
  return command(process.env.CVL_SSH, [control, 'sudo', '-n', ...args], { timeout: 90_000 });
}

function lab(desk) {
  const cluster = credentials();
  const run = (...args) => cli(desk, '--api', cluster.read('origin'), '--ca-cert', `${process.env.CVL_REGISTRY}/ca.pem`,
    '--session-file', join(cluster.root, 'session.json'), ...args);
  return {
    cluster, run,
    projects: name => run('project', '--organisation', cluster.read('org'), 'list').items.filter(one => one.name === name).length,
  };
}

const connection = (desk, words, wait) =>
  until(`The bar does not say “${words}”`, () => desk.has(state(words)), wait);

const byTitle = new Map(Object.entries(inventory).map(([route, { title }]) => [title, route]));
const screen = async desk => (await desk.nodes()).find(node => node.role === 'landmark' && byTitle.has(node.name));
const wordsOn = landmark => flat(landmark).map(node => node.name).filter(Boolean);

async function warmScreens(desk) {
  const visitors = {
    ...Object.fromEntries(listRoutes.map(route => [route, () => openScreen(desk, route)])),
    ...detailVisitors(desk, screenFixture(desk)),
  };
  const before = new Map();
  for (const [route, visit] of Object.entries(visitors)) {
    try {
      await visit();
      const landmark = await desk.waitFor(inventory[route].title, /landmark/);
      before.set(route, wordsOn(landmark).filter(word => ui.live.test(word)));
    } catch {
      await desk.key('Escape');
    }
  }
  return before;
}

async function walkOutage(desk, before) {
  const report = new Map();
  const inspect = async landmark => {
    const route = byTitle.get(landmark.name);
    if (!before.has(route) || report.has(route)) return;
    const observed = outageObservation(route, before.get(route), wordsOn(landmark));
    const picture = ['unmarked', 'unverified'].includes(observed) ?
      await desk.capture(`outage-${route.toLowerCase()}`, landmark.name) : null;
    report.set(route, { observed, picture });
  };

  // Detail screens may no longer be searchable when the installation is
  // unreachable. Back is the ordinary way to revisit the same warmed screens.
  let landmark = await until('No inventory screen remained after the outage', () => screen(desk));
  for (let step = 0; step < 4 * byTitle.size; step++) {
    await inspect(landmark);
    if (report.size === before.size) break;
    const previous = landmark.name;
    await desk.key('alt+Left');
    landmark = await until('Back did not reach another screen', async () => {
      const current = await screen(desk);
      return current && current.name !== previous && current;
    }, { seconds: 3 }).catch(() => null);
    if (!landmark) break;
  }
  return report;
}

async function typeProject(desk, name) {
  await go(desk, ui.projects);
  await desk.press(ui.newProject);
  await desk.fill(ui.name, name);
}

async function outage(desk, at) {
  const name = 'Made after the outage';
  const before = await warmScreens(desk);
  await go(desk, ui.projects);
  await desk.waitFor(new RegExp(ui.project));
  await typeProject(desk, name);
  guest('systemctl', 'stop', 'canaveral-core.service');
  let back = false;
  let observed;
  try {
    // What was typed stays, and is not sent twice.
    await desk.press(ui.create);
    await desk.waitFor(ui.unreachable);
    const entry = await desk.waitFor(ui.name, /entry/);
    requireConsole(await desk.readEntry(entry) === name, 'The form did not retain the typed draft during the outage');
    await connection(desk, 'Connection lost', NOTICES);
    await desk.key('Escape');
    observed = await walkOutage(desk, before);
    guest('systemctl', 'start', 'canaveral-core.service');
    back = true;
    await connection(desk, 'Connected', RECOVERS);
    await go(desk, ui.projects);
    await until('The projects did not come back by themselves', () => desk.has(new RegExp(ui.project)), RECOVERS);
  } finally {
    if (!back) guest('systemctl', 'start', 'canaveral-core.service');
  }
  requireConsole(at.projects(name) === 0, 'A change that could not be sent was made later without being asked again');
  await typeProject(desk, name);
  await desk.press(ui.create);
  await until('The API has no project after the installation came back', () => at.projects(name) === 1);
  return observed;
}

/** The installation answers nothing for some seconds. The window goes on. */
async function slow(desk) {
  await go(desk, ui.projects);
  guest('systemctl', 'kill', '--signal=STOP', 'cvl-console-api.service');
  let frozen = true;
  try {
    const start = performance.now();
    await go(desk, ui.storage);
    requireConsole(performance.now() - start < 12_000, 'The window did not go on while the installation was slow');
    await delay(4000);
    guest('systemctl', 'kill', '--signal=CONT', 'cvl-console-api.service');
    frozen = false;
    await until('The screen did not show what came late', async () =>
      !(await desk.nodes()).some(node => /^Loading\b/.test(node.name)), { seconds: 40 });
    await go(desk, ui.projects);
    await until('The projects did not come after a slow answer', () => desk.has(new RegExp(ui.project)), RECOVERS);
  } finally {
    if (frozen) guest('systemctl', 'kill', '--signal=CONT', 'cvl-console-api.service');
  }
}

/** A new password ends every other session of the account. */
async function ended(desk, at) {
  const name = 'Typed when the session ended';
  await typeProject(desk, name);
  const password = file => join(at.cluster.root, file);
  at.run('account', 'change-password', '--current-password-file', password('password'), '--new-password-file', password('new-password'));
  await connection(desk, 'Session ended', NOTICES);
  if (await desk.has(ui.create)) await desk.key('Escape');
  await until('Projects stay on the screen after the session ended', async () =>
    !(await desk.nodes()).some(node => node.name.includes(ui.project)), NOTICES);
  await go(desk, ui.connection);
  await signIn(desk, at.cluster.read('account'), at.cluster.read('new-password'), OWNER);
  await connection(desk, 'Connected', NOTICES);
  await go(desk, ui.projects);
  await until('The projects did not come back after signing in', () => desk.has(new RegExp(ui.project)), NOTICES);
  requireConsole(at.projects(name) === 0, 'What was typed when the session ended was sent by itself');
}

export async function trouble(desk, check) {
  const at = lab(desk);
  await connect(desk, at.cluster);
  await signIn(desk, at.cluster.read('account'), at.cluster.read('password'), OWNER);
  await desk.close();
  await desk.launch();
  await connection(desk, 'Connected', NOTICES);

  let outageResult;
  await check('304-7', async () => {
    const observed = await outage(desk, at);
    const bad = [...observed].filter(([, result]) => result.observed === 'unmarked');
    const missing = [...byTitle.values()].filter(route =>
      !observed.has(route) || observed.get(route).observed === 'unverified');
    outageResult = {
      status: bad.length ? 'failed' : missing.length ? 'not run' : 'passed',
      cause: bad.length ? 'console' : 'trial',
      reason: `Revisited ${observed.size} of ${byTitle.size} inventory routes after the cluster went away.` +
        (bad.length ? ` Data lacked an age on ${bad.map(([route]) => route).join(', ')}.` : '') +
        (missing.length ? ` No verified offline state on ${missing.join(', ')}.` : ''),
      picture: bad.find(([, value]) => value.picture)?.[1].picture ?? await desk.capture('trouble-back'),
    };
    return outageResult;
  });
  await desk.key('Escape');
  await check('296-4', async () => {
    await slow(desk);
    await ended(desk, at);
    return {
      ...outageResult,
      status: outageResult?.status ?? 'not run',
      reason: `The slow response and session end checks finished. ${outageResult?.reason ?? 'The outage walk did not finish.'}`,
    };
  });
}
