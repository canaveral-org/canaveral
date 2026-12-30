import { writeFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { cli, connect, credentials, go, OWNER, requireConsole, signIn } from './accounts.mjs';
import { ConsoleError, NotRun, TrialError, until } from './desktop.mjs';
import { flat, sayNames } from './privacy.mjs';
import { contains, exact, openServiceTab } from './steps.mjs';
import { screens as inventory, screenControls as ui, serviceTabs, unexpectedActions } from './screens-inventory.mjs';

export const listRoutes = [
  'Home', 'Connection', 'Account', 'Appearance', 'Installation', 'Organisations', 'Nodes', 'Placement',
  'Settings', 'Projects', 'Services', 'VirtualMachines', 'Queue', 'Routes', 'Databases', 'Dashboard',
];

export async function openScreen(desk, route) {
  const { title } = inventory[route];
  await go(desk, title);
  return desk.waitFor(title, /landmark/);
}

async function renameInstallation(desk, fixtureCLI) {
  await openScreen(desk, 'Installation');
  await desk.press(ui.rename);
  await desk.fill(ui.installationName, 'Trial Renamed in Console');
  await desk.press(ui.save);
  await until('The CLI did not observe the Console installation rename', () =>
    fixtureCLI('installation', 'show')?.name === 'Trial Renamed in Console');

  // Change version while the dialog holds the version from when it opened.
  await desk.press(ui.rename);
  const current = fixtureCLI('installation', 'show');
  fixtureCLI('installation', 'rename', 'Trial Renamed in CLI', '--version', String(current.version));
  await desk.fill(ui.installationName, 'Trial Unconfirmed Rename');
  await desk.press(ui.save);
  await desk.waitFor(ui.stale);
  requireConsole(fixtureCLI('installation', 'show')?.name === 'Trial Renamed in CLI',
    'The stale Console change replaced the newer CLI change');
  await desk.key('Escape');
  await until('Escape did not close the rename of the installation', async () => !await desk.has(ui.installationName));
  await desk.waitFor('Trial Renamed in CLI');
}

async function renameProject(desk, installed, openProject) {
  const { cluster, fixtureCLI } = installed;
  const id = cluster.read('project');
  const project = (...args) => fixtureCLI('project', '--organisation', cluster.read('org'), ...args);
  const name = 'Trial Project Renamed';
  const cliName = 'Trial Project from CLI';
  await openProject();
  await desk.press(ui.rename);
  await desk.fill(ui.name, name);
  await desk.press(ui.save);
  await until('The CLI did not observe the Console project rename', () => project('show', id).name === name);
  await desk.press(ui.rename);
  const before = project('show', id);
  project('update', id, '--version', String(before.version), cliName);
  await desk.fill(ui.name, name);
  await desk.press(ui.save);
  await desk.waitFor(ui.stale);
  requireConsole(project('show', id).name === cliName, 'The stale project rename replaced the CLI change');
  await desk.key('Escape');
  await desk.waitFor(exact(cliName));
}

async function renameAccount(desk, fixtureCLI) {
  await openScreen(desk, 'Account');
  const before = fixtureCLI('whoami').account;
  await desk.press(ui.changeName);
  await desk.fill(ui.name, '');
  await desk.press(ui.save);
  await desk.waitFor(ui.invalidName);
  requireConsole(fixtureCLI('whoami').account.displayName === before.displayName,
    'An empty name changed the account');
  const name = 'Trial Operator Renamed';
  await desk.fill(ui.name, name);
  await desk.press(ui.save);
  await until('The CLI did not observe the Console account rename', () => fixtureCLI('whoami').account.displayName === name);
  await desk.waitFor(contains(name));
}

async function removeDatabase(desk, project, openDatabase) {
  const data = project('database', 'list').items[0];
  if (!data) throw new TrialError('No disposable database was available to remove');
  await openDatabase();
  await desk.press(ui.removeDatabase);
  await desk.fill(ui.databaseName, 'wrong-database');
  await desk.press(ui.deleteData);
  await desk.waitFor(ui.wrongDatabaseName);
  requireConsole(project('database', 'show', data.id).version === data.version,
    'The wrongly confirmed deletion changed the database');
  await desk.fill(ui.databaseName, data.spec.name);
  await desk.press(ui.deleteData);
  await until('The database remained listed in the CLI after removal',
    () => !project('database', 'list').items.some(item => item.id === data.id));
}

async function renameResource(desk, project, kind, openResource) {
  const [before] = project(kind, 'list').items;
  if (!before) throw new TrialError(`The ${kind} edit fixture is missing`);
  const edit = new RegExp(`^(?:${ui.edit(before.spec.name).map(name => contains(name).source).join('|')})$`);
  const read = () => project(kind, 'show', before.id);
  await openResource();
  await desk.press(edit);
  await desk.fill(ui.name, '');
  await desk.press(ui.save);
  await desk.waitFor(ui.invalidName);
  requireConsole(read().version === before.version, `An empty name changed the ${kind}`);
  const name = `${before.spec.name}-renamed`;
  await desk.fill(ui.name, name);
  await desk.press(ui.save);
  await until(`The CLI did not observe the Console ${kind} rename`, () => read().spec.name === name);
  await desk.waitFor(contains(name));
}

async function projectLifecycle(desk, { cluster, fixtureCLI }, openProject) {
  const name = 'Trial Empty Project';
  const project = (...args) => fixtureCLI('project', '--organisation', cluster.read('org'), ...args);
  const byName = value => project('list').items.find(item => item.name === value);
  await openScreen(desk, 'Projects');
  await desk.press(ui.newProject);
  await desk.fill(ui.name, '');
  await desk.press(ui.create);
  await desk.waitFor(ui.invalidName);
  await desk.fill(ui.name, name);
  await desk.press(ui.create);
  await until('The CLI did not observe the Console creating the project', () => byName(name));
  await desk.waitFor(contains(ui.openProject(name)), /button|link/);

  await openProject();
  await desk.press(ui.deleteProject);
  await desk.press(ui.confirmProjectDeletion);
  await desk.waitFor(ui.projectNotEmpty);
  requireConsole(project('show', cluster.read('project')).name === 'Trial Project',
    'Deleting a project with workloads changed its installed record');
  await desk.key('Escape');

  await go(desk, name);
  await desk.press(ui.projectSettings);
  await desk.press(ui.deleteProject);
  await desk.press(ui.confirmProjectDeletion);
  await until('The CLI still listed the disposable empty project after deletion', () => !byName(name));
}

async function bindDatabase(desk, project, openDatabase) {
  const data = project('database', 'list').items[0];
  const service = project('service', 'list').items[0];
  if (!data || !service) throw new TrialError('The database connection fixture is incomplete');
  const serviceId = () => project('database', 'show', data.id).serviceId;
  await openDatabase();
  await desk.press(ui.bindDatabase);
  await desk.press(ui.bindDatabase);
  await until('The CLI did not observe the new database connection', () => serviceId() === service.id);
  await desk.press(ui.changeBinding);
  await desk.press(ui.bindDatabase);
  await desk.waitFor(ui.sameBinding);
  requireConsole(serviceId() === service.id, 'The refused database connection changed the assigned service');
  await desk.key('Escape');
  await desk.press(ui.unbindDatabase);
  await desk.press(ui.unbindDatabase);
  await until('The CLI did not observe the database disconnection', () => serviceId() == null);
}

async function changeSetting(desk, fixtureCLI) {
  const key = 'paused_microvm.retention';
  const read = () => fixtureCLI('settings', 'show', key);
  const before = read();
  await openScreen(desk, 'Settings');
  await desk.press(ui.changeSetting(before.name));
  await desk.fill(ui.days, 'one');
  await desk.press(ui.save);
  await desk.waitFor(ui.invalidNumber);
  requireConsole(read().version === before.version, 'Invalid retention changed the setting');
  const expected = before.value + 1;
  await desk.fill(ui.days, String(expected));
  await desk.press(ui.save);
  await until('The CLI did not observe the Console setting change', () => read().value === expected);
  await desk.press(ui.resetSetting(before.name));
  await desk.press(ui.reset);
  await until('The CLI did not observe the Console restoring the default setting',
    () => read().source === 'default' && read().value === before.default);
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

function writeSpec(desk, name, spec) {
  const file = join(desk.work, name + '.json');
  writeFileSync(file, JSON.stringify(spec), { mode: 0o600 });
  return file;
}

function stageService(desk, project) {
  const match = /^([^/]+)\/(.+)@(sha256:[a-f0-9]{64})$/.exec(process.env.CVL_IMAGE ?? '');
  if (!match) throw new TrialError('The lab registry did not provide a digest for the service screen fixture');
  const [, registry, repository, digest] = match;
  const name = 'trial-web';
  const spec = writeSpec(desk, 'service', {
    schemaVersion: 1, name,
    workload: { kind: 'service', config: {
      architecture: 'x86_64', replicas: 1, containers: [{
        name: 'web', image: { registry, repository, digest },
        resources: { cpuMillicores: 100, memoryBytes: 33554432, diskBytes: 0, gpuMemoryBytes: 0 },
        command: ['/bin/true'], args: [], ports: [{ name: 'http', port: 8080 }],
        restartPolicy: 'always', volumes: [], secrets: [],
      }],
    } },
  });
  project('service', 'create', '--spec', spec);
  return project('service', 'show', name);
}

function stageVm(desk, project) {
  const id = randomUUID();
  const image = randomUUID();
  // Only metadata is installed in this control-only fixture. No VM is booted.
  project('image', 'add', 'Trial system image', '--from', 'https://images.example.invalid/base.qcow2',
    '--checksum', 'sha256:' + 'ab'.repeat(32), '--architecture', 'aarch64', '--format', 'qcow2', '--id', image);
  const spec = writeSpec(desk, 'vm', {
    schemaVersion: 1, name: 'trial-vm',
    workload: { kind: 'vm', config: {
      architecture: 'aarch64', boot: { platform: 'linux', image: { id: image } },
      resources: { cpuMillicores: 1000, memoryBytes: 1073741824, diskBytes: 2147483648, gpuMemoryBytes: 0 },
      secrets: [], volumes: [],
    } },
  });
  project('vm', 'create', id, '--spec', spec);
  return project('vm', 'show', id);
}

export function stageRequest(desk, project, options = {}) {
  const id = randomUUID();
  const spec = writeSpec(desk, 'ephemeral', {
    kind: 'linux_sandbox', workloadKind: 'general',
    image: 'trial/sandbox', imageSource: 'installation', architecture: 'aarch64',
    resources: { cpuMillicores: 1000, memoryBytes: 1073741824, diskBytes: 1073741824, gpuMemoryBytes: 0 },
    durationSeconds: 3600, access: [], priority: 1, preemptible: false, ...options,
  });
  project('environment', 'request', id, '--spec', spec);
  return project('environment', 'show', id);
}

function stageRoute(desk, project, serviceId) {
  const id = randomUUID();
  const spec = writeSpec(desk, 'route', {
    schemaVersion: 1, name: 'trial-address',
    workload: { kind: 'route', config: {
      listener: { kind: 'https', hostname: 'trial.example.com' },
      backend: { kind: 'service', serviceId, port: 'http' }, audience: 'public',
    } },
  });
  project('route', 'create', id, '--spec', spec);
  return project('route', 'show', id);
}

function stageDatabase(project) {
  const id = randomUUID();
  project('database', 'create', id, '--name', 'trial-data', '--engine', 'sqlite');
  return project('database', 'show', id);
}

export function screenFixture(desk) {
  const cluster = credentials();
  const fixtureCLI = (...args) => cli(desk, '--api', cluster.read('origin'), '--ca-cert',
    `${process.env.CVL_REGISTRY}/ca.pem`, '--session-file', `${cluster.root}/session.json`, ...args);
  const scope = ['--organisation', cluster.read('org'), '--project', cluster.read('project')];
  const project = (kind, ...args) => kind === 'route' || kind === 'vm'
    ? fixtureCLI('permanent', ...scope, kind, ...args)
    : fixtureCLI(kind, ...scope, ...args);
  return { cluster, fixtureCLI, project };
}

export function detailVisitors(desk, { fixtureCLI, project }) {
  let service;
  const openRow = async (parent, row, name) => {
    await openScreen(desk, parent);
    await desk.press(row);
    if (name) await desk.waitFor(exact(name));
  };
  return {
    Organisation: () => openRow('Organisations', ui.openOrganisation, 'Trial Workshop'),
    Node: async () => {
      const nodes = fixtureCLI('node', 'list')?.items;
      if (nodes?.length !== 1) throw new TrialError('Expected one installed machine for the screen walk');
      const { name } = nodes[0];
      await go(desk, name);
      await desk.waitFor(exact(name));
    },
    ProjectCanvas: () => go(desk, 'Trial Project'),
    Project: async () => {
      await go(desk, 'Trial Project');
      await desk.press(ui.projectSettings);
    },
    NewService: async () => {
      await openScreen(desk, 'Services');
      await desk.press(ui.newService);
    },
    Service: async () => {
      service ??= stageService(desk, project);
      const name = service.spec.name;
      await go(desk, `${name}, Trial Project`, name);
      await desk.waitFor(exact(name));
    },
    Vm: async () => {
      const vm = project('vm', 'list').items[0] ?? stageVm(desk, project);
      await openRow('VirtualMachines', ui.vm, vm.spec.name);
    },
    Ephemeral: async () => {
      const request = project('environment', 'list').items[0] ?? stageRequest(desk, project);
      await openRow('Queue', ui.request);
      await desk.waitFor(contains(request.spec.image));
      if (request.lease == null) await desk.waitFor(ui.noLease);
    },
    RouteDetail: async () => {
      service ??= project('service', 'list').items[0] ?? stageService(desk, project);
      const route = project('route', 'list').items[0] ?? stageRoute(desk, project, service.id);
      await openRow('Routes', ui.route, route.spec.name);
    },
    Database: async () => {
      const data = project('database', 'list').items[0] ?? stageDatabase(project);
      const name = data.spec.name;
      await go(desk, `${name}, Trial Project`, name);
      await desk.waitFor(contains(name));
    },
  };
}

const emptyKinds = {
  Services: ['service'], VirtualMachines: ['vm'], Queue: ['environment'],
  Routes: ['route'], Databases: ['database', 'volume'],
};

export async function screens(desk, check) {
  const installed = screenFixture(desk);
  const { cluster, fixtureCLI, project } = installed;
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
  const actionFaults = [];
  const inspect = (content, route) => {
    const unexpected = unexpectedActions(flat(content), route);
    if (unexpected.length) {
      faults.push(new TrialError(`${route} has ${unexpected.length} action(s) that the inventory misses: ${sayNames(unexpected, [...desk.secrets])}`));
    }
  };
  // Only these say something of our own. Any other error may repeat what it read.
  const incomplete = async (route, error, report = faults) => {
    const said = await desk.said().catch(() => '');
    const ours = error instanceof ConsoleError || error instanceof TrialError;
    const ErrorType = error instanceof ConsoleError ? ConsoleError : TrialError;
    const image = await desk.capture(`screens-${route.toLowerCase().replace(/[^a-z0-9]+/g, '-')}-failed`).catch(() => null);
    report.push(new ErrorType(`${route} was not finished${ours ? `: ${error.message}` : ''}${said ? `. The window said: ${said}` : ''}${image ? ` (${image})` : ''}`));
  };
  let picture = null;
  let visited = 0;
  let compared = 0;
  let empty = 0;
  let tabsVisited = false;
  for (const route of listRoutes) {
    try {
      inspect(await openScreen(desk, route), route);
      visited++;
      if (fixture[route]) {
        const name = fixture[route]();
        if (!name) throw new TrialError(`The CLI comparison fixture is incomplete for ${route}`);
        await desk.waitFor(contains(name));
        compared++;
      }
      if (emptyKinds[route]) {
        for (const kind of emptyKinds[route]) {
          if (project(kind, 'list')?.items?.length !== 0) throw new TrialError(`The ${route} fixture is not empty`);
        }
        await desk.waitFor(ui.empty[route]);
        empty++;
      }
      if (route === 'Account') picture = await desk.capture('screens-account', OWNER);
    } catch (error) {
      await incomplete(route, error);
      await desk.key('Escape');
    }
  }

  const details = detailVisitors(desk, installed);
  for (const [route, visit] of Object.entries(details)) {
    try {
      await visit();
      inspect(await desk.waitFor(inventory[route].title, /landmark/), route);
      visited++;
      if (route === 'Service') {
        await visitServiceTabs(desk);
        tabsVisited = true;
      }
    } catch (error) {
      await incomplete(route, error);
      await desk.key('Escape');
    }
  }

  const actions = [
    ['installation rename', () => renameInstallation(desk, fixtureCLI)],
    ['virtual machine rename', () => renameResource(desk, project, 'vm', details.Vm)],
    ['route rename', () => renameResource(desk, project, 'route', details.RouteDetail)],
    ['database connection', () => bindDatabase(desk, project, details.Database)],
    ['database removal', () => removeDatabase(desk, project, details.Database)],
    ['project creation and deletion', () => projectLifecycle(desk, installed, details.Project)],
    ['project rename', () => renameProject(desk, installed, details.Project)],
    ['cluster setting', () => changeSetting(desk, fixtureCLI)],
    ['account rename', () => renameAccount(desk, fixtureCLI)],
  ];
  let actionPairs = 0;
  for (const [label, exercise] of actions) {
    try { await exercise(); actionPairs++; }
    catch (error) {
      await incomplete(label, error, actionFaults);
      await desk.key('Escape');
    }
  }

  await check('296-2', () => {
    failWith(faults);
    return {
      status: 'not run', reason: `${compared} list or account screens matched CLI values and ${empty} empty lists matched the CLI. Full field parity and live edits on all routes remain.`, picture,
    };
  });

  await check('296-3', () => {
    failWith([...faults, ...actionFaults]);
    const tabs = tabsVisited ? ' Visited the five service tabs.' : ' Five-tab service panel evidence is pending.';
    throw new NotRun(`${actionPairs} scenarios verified a change in the CLI and a refusal in plain words.${tabs} Other actions and refusals remain.`);
  });

  await check('302-3', () => {
    failWith([...faults, ...actionFaults]);
    return { status: 'not run', reason: `Opened ${visited} of ${Object.keys(inventory).length} inventory screens. The full action list and Mac comparison remain.`, picture };
  });
}
