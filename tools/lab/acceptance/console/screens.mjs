import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { cli, connect, credentials, go, OWNER, requireConsole, signIn } from './accounts.mjs';
import { ConsoleError, NotRun, TrialError, until } from './desktop.mjs';
import { flat, sayNames } from './privacy.mjs';
import { openServiceTab } from './steps.mjs';
import { screens as inventory, serviceTabs, unexpectedActions } from './screens-inventory.mjs';

const listRoutes = [
  'Home', 'Connection', 'Account', 'Appearance', 'Installation', 'Organisations', 'Nodes', 'Placement',
  'Settings', 'Projects', 'Services', 'VirtualMachines', 'Queue', 'Routes', 'Databases', 'Dashboard',
];

async function open(desk, route) {
  const { title } = inventory[route];
  await go(desk, title);
  return desk.waitFor(title, /landmark/);
}

async function renameInstallation(desk, fixtureCLI) {
  await open(desk, 'Installation');
  await desk.press('Rename');
  await desk.fill('Installation name', 'Trial Renamed in Console');
  await desk.press('Save');
  await until('The CLI did not observe the Console installation rename', () =>
    fixtureCLI('installation', 'show')?.name === 'Trial Renamed in Console');

  // Change version while the dialog holds the version from when it opened.
  await desk.press('Rename');
  const current = fixtureCLI('installation', 'show');
  fixtureCLI('installation', 'rename', 'Trial Renamed in CLI', '--version', String(current.version));
  await desk.fill('Installation name', 'Trial Unconfirmed Rename');
  await desk.press('Save');
  await desk.waitFor(/^Someone changed this while you were editing it/);
  requireConsole(fixtureCLI('installation', 'show')?.name === 'Trial Renamed in CLI',
    'The stale Console change replaced the newer CLI change');
  await desk.key('Escape');
  await until('Escape did not close the rename of the installation', async () => !await desk.has('Installation name'));
  await desk.waitFor('Trial Renamed in CLI');
}

export async function visitServiceTabs(desk) {
  for (const tab of serviceTabs) await openServiceTab(desk, tab);
}

/** Everything that went wrong on the walk, not only the first of it. */
function failWith(faults) {
  if (!faults.length) return;
  const ErrorType = faults.some(fault => fault instanceof ConsoleError) ? ConsoleError : TrialError;
  throw new ErrorType(faults.map(fault => fault.message).join('. '));
}

function stageService(desk, cli, cluster) {
  const match = /^([^/]+)\/(.+)@(sha256:[a-f0-9]{64})$/.exec(process.env.CVL_IMAGE ?? '');
  if (!match) throw new TrialError('The lab registry did not provide a digest for the service screen fixture');
  const [, registry, repository, digest] = match;
  const name = 'trial-web';
  const spec = join(desk.work, 'service.json');
  writeFileSync(spec, JSON.stringify({
    schemaVersion: 1, name,
    workload: { kind: 'service', config: {
      architecture: 'x86_64', replicas: 1, containers: [{
        name: 'web', image: { registry, repository, digest },
        resources: { cpuMillicores: 100, memoryBytes: 33554432, diskBytes: 0, gpuMemoryBytes: 0 },
        command: ['/bin/true'], args: [], ports: [], restartPolicy: 'always', volumes: [], secrets: [],
      }],
    } },
  }), { mode: 0o600 });
  const service = (...args) => cli('service', '--organisation', cluster.read('org'), '--project', cluster.read('project'), ...args);
  service('create', '--spec', spec);
  if (service('show', name)?.spec?.name !== name &&
      !service('list')?.items.some(item => item.name === name || item.spec?.name === name)) {
    throw new TrialError('The installed cluster did not list the seeded service');
  }
  return name;
}

export async function screens(desk, check) {
  const cluster = credentials();
  const fixtureCLI = (...args) => cli(desk, '--api', cluster.read('origin'), '--ca-cert',
    `${process.env.CVL_REGISTRY}/ca.pem`, '--session-file', `${cluster.root}/session.json`, ...args);
  let signedIn = false;
  await check('keyboard-input', async () => {
    await connect(desk, cluster);
    await signIn(desk, cluster.read('account'), cluster.read('password'), OWNER);
    await desk.close();
    await desk.launch();
    await desk.waitFor(new RegExp(OWNER));
    signedIn = true;
    return {
      status: 'passed',
      reason: `Typed the TLS link and signed in with real keys. Accessibility readback required ${desk.retyped} retries.`,
    };
  });
  if (!signedIn) throw new NotRun('The keyboard sign-in prerequisite did not finish');

  const fixture = {
    Account: () => fixtureCLI('whoami').account.displayName,
    Installation: () => fixtureCLI('installation', 'show').name,
    Organisations: () => fixtureCLI('org', 'show', cluster.read('org')).name,
    Projects: () => fixtureCLI('project', '--organisation', cluster.read('org'), 'show', cluster.read('project')).name,
  };
  const faults = [];
  const inspect = (content, route) => {
    const unexpected = unexpectedActions(flat(content), route);
    if (unexpected.length) {
      faults.push(new TrialError(`${route} has ${unexpected.length} action(s) that the inventory misses: ${sayNames(unexpected, [...desk.secrets])}`));
    }
  };
  // Only these say something of our own. Any other error may repeat what it read.
  const incomplete = async (route, error) => {
    const said = await desk.said().catch(() => '');
    const ours = error instanceof ConsoleError || error instanceof TrialError;
    const ErrorType = error instanceof ConsoleError ? ConsoleError : TrialError;
    faults.push(new ErrorType(`${route} was not finished${ours ? `: ${error.message}` : ''}${said ? `. The window said: ${said}` : ''}`));
  };
  let picture = null;
  let visited = 0;
  let compared = 0;
  let tabsVisited = false;
  for (const route of listRoutes) {
    try {
      inspect(await open(desk, route), route);
      visited++;
      if (fixture[route]) {
        const name = fixture[route]();
        if (!name) throw new TrialError(`The CLI comparison fixture is incomplete for ${route}`);
        await desk.waitFor(new RegExp(name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
        compared++;
      }
      if (route === 'Account') picture = await desk.capture('screens-account', OWNER);
    } catch (error) {
      await incomplete(route, error);
      await desk.key('Escape');
    }
  }

  const details = {
    Organisation: async () => {
      await open(desk, 'Organisations');
      await desk.press(/^Open organisation Trial Workshop/);
      await desk.waitFor('Trial Workshop');
    },
    Node: async () => {
      const nodes = fixtureCLI('node', 'list')?.items;
      if (nodes?.length !== 1) throw new TrialError('Expected one installed machine for the screen walk');
      const name = nodes[0].name;
      await go(desk, name);
      await desk.waitFor(name);
    },
    ProjectCanvas: () => go(desk, 'Trial Project'),
    Project: async () => {
      await go(desk, 'Trial Project');
      await desk.press('Settings');
    },
    NewService: async () => {
      await open(desk, 'Services');
      await desk.press('New service');
    },
    Service: async () => {
      const name = stageService(desk, fixtureCLI, cluster);
      await go(desk, `${name}, Trial Project`, name);
      await desk.waitFor(name);
      const tabs = (await desk.nodes()).filter(node => node.role === 'page tab').map(node => node.name);
      if (serviceTabs.every(tab => tabs.includes(tab))) {
        await visitServiceTabs(desk);
        tabsVisited = true;
      }
    },
  };
  for (const [route, visit] of Object.entries(details)) {
    try {
      await visit();
      inspect(await desk.waitFor(inventory[route].title, /landmark/), route);
      visited++;
    } catch (error) {
      await incomplete(route, error);
      await desk.key('Escape');
    }
  }

  try { await renameInstallation(desk, fixtureCLI); }
  catch (error) { await incomplete('The rename of the installation', error); }

  await check('296-2', () => {
    failWith(faults);
    return {
      status: 'not run', reason: `${compared} installed screens matched CLI values, including live rename. Detail and empty-state parity are pending.`, picture,
    };
  });

  await check('296-3', () => {
    failWith(faults);
    const tabs = tabsVisited ? ' Visited the five service tabs.' : ' Five-tab service panel evidence is pending.';
    throw new NotRun(`Installation rename and stale refusal exercised.${tabs} Remaining actions and refusals are pending.`);
  });

  await check('302-3', () => {
    failWith(faults);
    return { status: 'not run', reason: `Opened ${visited} inventory screens. Remaining detail routes, actions, and Mac comparison are pending.`, picture };
  });
}
