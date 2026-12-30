import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { cli, connect, credentials, enterLink, go, OWNER, requireConsole, signIn, stateDirectory } from './accounts.mjs';
import { installTrialPackage } from './package.mjs';
import { ConsoleError, TrialError, until } from './desktop.mjs';
import { exact, expiredLink, operationIds } from './steps.mjs';

const ui = {
  connect: 'Connect to a cluster',
  switcher: /^Cluster connection,/,
  add: /^Connect to another\b/,
  connection: 'Connection',
  accountArea: 'Account',
  previousAccountShortcut: 'ctrl+6',
  installation: 'Installation',
  projects: 'Projects',
  project: /^Open project Trial Project\b/,
  nodes: 'Cluster',
  signIn: 'Sign in',
  account: 'Account ID',
  expired: /(?:This link no longer works|link has expired)/i,
  manage: /^More for /,
  forget: 'Remove from this computer',
  forgetNamed: /^Remove .+ from this computer$/,
  keepsRunning: /the cluster itself keeps running/i,
  deleteCluster: /^(?:Delete|Destroy) (?:this )?cluster$/i,
  older: /installation is older than the Console/i,
  newer: /installation can do more than the Console knows/i,
};

const names = ['Trial Current', 'Trial Previous'];
const places = [ui.projects, ui.nodes];
const menuItem = /menu item|button/;

const fixture = (desk, cluster, ...args) => cli(desk, '--api', cluster.read('origin'), '--ca-cert',
  join(process.env.CVL_REGISTRY, 'ca.pem'), '--session-file', join(cluster.root, 'session.json'), ...args);

async function login(desk, cluster) {
  await signIn(desk, cluster.read('account'), cluster.read('password'), OWNER);
}

async function switcher(desk, choice) {
  await desk.click(ui.switcher, /button/);
  await desk.click(choice, menuItem);
}

async function visit(desk, place) {
  await go(desk, place);
  await desk.waitFor(place, /landmark/);
}

async function noAccess(desk, cluster) {
  await desk.waitFor(ui.account, /entry/);
  await desk.waitFor(ui.signIn, /button/);
  requireConsole(!await desk.has(ui.project), 'A link by itself exposed project data in the Console');
  const status = desk.output('curl', ['--silent', '--max-time', '10', '--output', '/dev/null', '--write-out',
    '%{http_code}', '--cacert', join(process.env.CVL_REGISTRY, 'ca.pem'), cluster.read('origin') + '/api/v1/me']);
  if (status !== '401') throw new TrialError('The fixture did not establish its expected signed-out response');
}

export async function clusters(desk, check) {
  const controls = names.map((_, index) => credentials(index));
  const [current, previous] = controls;
  const contracts = controls.map(control => operationIds(JSON.parse(readFileSync(join(control.root, 'openapi.json'), 'utf8'))));
  const currentOnly = [...contracts[0]].filter(operation => !contracts[1].has(operation));
  if (!currentOnly.includes('getSecretsKey')) throw new TrialError('The two installed binary contracts did not have the selected API difference');

  await check('304-1', () => ({ status: 'not run', reason: 'Cluster creation waits for CVRL-207. The Linux runner also cannot exercise the first-use Mac flow.' }));

  let switching;
  await check('304-6', async () => {
    await connect(desk, current, { title: names[0] });
    await login(desk, current);
    await visit(desk, places[0]);
    await desk.waitFor(ui.project, /button/);
    await desk.close();
    await desk.launch();
    await desk.waitFor(places[0], /landmark/);

    await switcher(desk, ui.add);
    await connect(desk, previous, { title: names[1], alreadyOpen: true });
    await login(desk, previous);
    await visit(desk, places[1]);
    await desk.close();
    await desk.launch();
    await desk.waitFor(places[1], /landmark/);

    for (const index of [0, 1]) {
      await switcher(desk, new RegExp(`^${names[index]}(?:,|$)`));
      await desk.waitFor(new RegExp(`^Cluster connection, ${names[index]},`), /button/);
      await desk.waitFor(places[index], /landmark/);
    }
    switching = true;
    return {
      status: 'passed', picture: await desk.capture('clusters-switch', places[1]),
      reason: 'Switched both ways from the upper-left control. Each signed-in installation returned to its own screen.',
    };
  });
  await check('296-1', () => ({
    status: 'not run',
    reason: switching ? 'Switching both ways worked on Linux. Account steps are graded by accounts and the Mac walk remains pending.'
      : 'This run did not complete switching both ways. Account steps are graded by accounts.',
  }));

  await check('304-5', () => desk.inFreshHome(async () => {
    await desk.launch();
    await desk.click(ui.connect);
    await enterLink(desk, expiredLink(current.read('link')));
    await desk.waitFor(ui.expired);
    await desk.close();
    await desk.launch();
    await connect(desk, current, { title: names[0] });
    await noAccess(desk, current);
    return {
      status: 'passed',
      reason: 'The elapsed validity date was explained. A current link reached the sign-in form and disclosed no project data, and the installation required authentication.',
    };
  }));

  await check('304-3', () => desk.inFreshHome(async () => {
    const expected = fixture(desk, current, 'installation', 'show');
    await desk.launch();
    await connect(desk, current, { title: names[0] });
    await noAccess(desk, current);
    await login(desk, current);
    await visit(desk, ui.installation);
    requireConsole(expected?.name === names[0], 'The installed cluster has a different name from the trial fixture');
    await desk.waitFor(exact(expected.name));
    await desk.close();
    await desk.launch();
    await desk.waitFor(ui.installation, /landmark/);
    await desk.waitFor(exact(expected.name));
    return {
      status: 'not run', picture: await desk.capture('clusters-fresh-client', expected.name),
      reason: 'An isolated new Console home used only the link and account to open the same installation. A second computer remains to be checked.',
    };
  }));

  await check('304-8', async () => {
    await desk.launch();
    await visit(desk, ui.connection);
    const before = fixture(desk, current, 'installation', 'show');
    await desk.click(new RegExp(`${ui.manage.source}.*${names[0]}`, 'i'), menuItem);
    await desk.click(ui.forget, menuItem);
    await desk.waitFor(ui.keepsRunning);
    await desk.press(ui.forgetNamed);
    await until('The Console still listed the forgotten profile', async () => {
      const directory = join(stateDirectory(desk), 'profiles');
      return existsSync(directory) && !(await desk.nodes()).some(node =>
        node.name.startsWith(names[0] + ',') || /more for trial current/i.test(node.name));
    });
    const after = fixture(desk, current, 'installation', 'show');
    requireConsole(before.id === after.id && before.name === after.name && before.version === after.version,
      'The real installation changed when the local connection was removed');
    const deleteOffered = await desk.has(ui.deleteCluster);
    return {
      status: 'not run', picture: await desk.capture('clusters-removed-local', ui.connection),
      reason: 'The confirmation said the installation keeps running and an independent CLI sign-in verified its unchanged state. ' +
        (deleteOffered ? 'Deleting the installation was not exercised.' : 'The Console offered no delete-cluster action to compare.'),
    };
  });

  await check('300-6', async () => {
    const observed = [];
    for (const [index, revision] of ['current', 'previous'].entries()) {
      const control = controls[1 - index];
      await desk.inFreshHome(async () => {
        installTrialPackage(revision);
        await desk.launch();
        await connect(desk, control, { title: names[1 - index] });
        await login(desk, control);
        await desk.close();
        await desk.launch();
        if (revision === 'current') await visit(desk, ui.connection);
        else {
          await desk.key(ui.previousAccountShortcut);
          await desk.waitFor(ui.accountArea, /landmark/);
          await desk.click(ui.connection, /button|tab/);
          await desk.waitFor(ui.connection, /landmark/);
        }
        const notice = index === 0 ? ui.older : ui.newer;
        const explained = await until('No compatibility notice', () => desk.has(notice), { seconds: 5 }).catch(() => false);
        const picture = await desk.capture(`clusters-${revision}-console`, ui.connection);
        observed.push({ revision, explained, picture });
      });
    }
    if (observed.some(item => !item.explained)) {
      throw new ConsoleError(`The ${observed.filter(item => !item.explained).map(item => item.revision).join(' and ')} Console signed in across an API difference but did not explain it on Connection`);
    }
    return { status: 'not run', picture: observed[0].picture,
      reason: 'Both installed Linux versions described the other API version. The Mac acceptance check remains pending.' };
  });
}
