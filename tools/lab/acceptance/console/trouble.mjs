import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { cli, connect, credentials, go, OWNER, PROFILE_TITLE, requireConsole, signIn } from './accounts.mjs';
import { command, ConsoleError, TrialError, until } from './desktop.mjs';

const PROJECT = 'Trial Project';
const UNREACHABLE = /could not reach the installation|cannot be reached/i;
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

// The side bar says Storage. Find or do lists what is on that screen.
const place = (desk, name) => go(desk, name === 'Storage' ? 'Databases' : name);

/** Nothing that was read before stands there as if it were still so. */
async function saysItIsOld(desk, name) {
  await until(`“${name}” stays on the screen as if it were current`, async () => {
    const nodes = await desk.nodes();
    return !nodes.some(node => node.name.includes(name)) || nodes.some(node => UNREACHABLE.test(node.name));
  }, NOTICES);
}

async function typeProject(desk, name) {
  await go(desk, 'Projects');
  await desk.press('New project');
  await desk.fill('Name', name);
}

async function outage(desk, at) {
  const name = 'Made after the outage';
  await go(desk, 'Projects');
  await desk.waitFor(new RegExp(PROJECT));
  await typeProject(desk, name);
  guest('systemctl', 'stop', 'canaveral-core.service');
  let back = false;
  try {
    // What was typed stays, and is not sent twice.
    await desk.press('Create');
    await desk.waitFor(UNREACHABLE);
    requireConsole(await desk.has(name) || await desk.has('Name'), 'The form closed when the installation could not be reached');
    await connection(desk, 'Connection lost', NOTICES);
    await desk.key('Escape');
    await saysItIsOld(desk, PROJECT);
    for (const name of ['Cluster', 'Storage', 'Projects']) {
      await place(desk, name);
      await until(`${name} does not say that the installation cannot be reached`, async () =>
        (await desk.nodes()).some(node => UNREACHABLE.test(node.name)), NOTICES);
      await saysItIsOld(desk, PROJECT);
    }
    guest('systemctl', 'start', 'canaveral-core.service');
    back = true;
    await connection(desk, 'Connected', RECOVERS);
    await until('The projects did not come back by themselves', () => desk.has(new RegExp(PROJECT)), RECOVERS);
  } finally {
    if (!back) guest('systemctl', 'start', 'canaveral-core.service');
  }
  requireConsole(at.projects(name) === 0, 'A change that could not be sent was made later without being asked again');
  await typeProject(desk, name);
  await desk.press('Create');
  await until('The API has no project after the installation came back', () => at.projects(name) === 1);
}

/** The installation answers nothing for some seconds. The window goes on. */
async function slow(desk) {
  await go(desk, 'Projects');
  guest('systemctl', 'kill', '--signal=STOP', 'cvl-console-api.service');
  let frozen = true;
  try {
    const start = performance.now();
    await place(desk, 'Storage');
    requireConsole(performance.now() - start < 12_000, 'The window did not go on while the installation was slow');
    await delay(4000);
    guest('systemctl', 'kill', '--signal=CONT', 'cvl-console-api.service');
    frozen = false;
    await until('The screen did not show what came late', async () =>
      !(await desk.nodes()).some(node => /^Loading\b/.test(node.name)), { seconds: 40 });
    await go(desk, 'Projects');
    await until('The projects did not come after a slow answer', () => desk.has(new RegExp(PROJECT)), RECOVERS);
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
  if (await desk.has('Create')) await desk.key('Escape');
  await until('Projects stay on the screen after the session ended', async () =>
    !(await desk.nodes()).some(node => node.name.includes(PROJECT)), NOTICES);
  await go(desk, 'Connection');
  await signIn(desk, at.cluster.read('account'), at.cluster.read('new-password'), OWNER);
  await connection(desk, 'Connected', NOTICES);
  await go(desk, 'Projects');
  await until('The projects did not come back after signing in', () => desk.has(new RegExp(PROJECT)), NOTICES);
  requireConsole(at.projects(name) === 0, 'What was typed when the session ended was sent by itself');
}

export async function trouble(desk, check) {
  const at = lab(desk);
  await connect(desk, at.cluster);
  await signIn(desk, at.cluster.read('account'), at.cluster.read('password'), OWNER);
  await desk.close();
  await desk.launch();
  await connection(desk, 'Connected', NOTICES);

  let outageError;
  await check('304-7', async () => {
    try { await outage(desk, at); } catch (error) { outageError = error; throw error; }
    return {
      status: 'passed',
      reason: 'Stopped the installed cluster: four screens said that it cannot be reached and showed nothing old as current. After it came back they filled by themselves.',
      picture: await desk.capture('trouble-back'),
    };
  });
  await desk.key('Escape');
  await check('296-4', async () => {
    if (outageError) throw outageError instanceof ConsoleError ? outageError : new TrialError('The outage could not be tried');
    await slow(desk);
    await ended(desk, at);
    return {
      status: 'passed',
      reason: 'Went on working while the cluster was away, answered late, and ended the session. What was typed was neither lost during the outage nor sent by itself.',
    };
  });
}
