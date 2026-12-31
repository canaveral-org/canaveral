import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { cli, connect, credentials, enterLink, go, OWNER, requireConsole, signIn, stateDirectory } from './accounts.mjs';
import { installCompatibilityPackage } from './package.mjs';
import { ConsoleError, TrialError, until } from './desktop.mjs';
import { contains, exact, expiredLink, operationIds } from './steps.mjs';
import { screenFixture, stageRequest } from './screens.mjs';

const ui = {
  connect: 'Connect to a cluster',
  link: 'Connection link',
  switcher: /^Cluster connection,/,
  add: /^Connect to another\b/,
  connection: 'Connection',
  installation: 'Installation',
  projects: 'Projects',
  previousProjectsShortcut: 'ctrl+2',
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
  settings: 'Settings',
  missingSettings: /(?:older than the Console.*Settings|(?:does not have|does not work with it:) Settings)/i,
  queue: 'Queue',
  request: /^Open request .*trial\/sandbox\b/i,
  requestDetail: 'Ephemeral request',
  refused: /\bRefused\b/i,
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
  const contracts = controls.map(control => JSON.parse(readFileSync(join(control.root, 'openapi.json'), 'utf8')));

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
    await desk.waitFor(ui.connection, /landmark/);
    const opensLink = await until('The cluster menu did not open the link form', () => desk.has(ui.link),
      { seconds: 3 }).catch(() => false);
    const menuPicture = opensLink ? null : await desk.capture('clusters-link-form-closed', ui.connection);
    if (!opensLink) await desk.press(ui.connect);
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
      status: opensLink ? 'passed' : 'failed', cause: opensLink ? 'trial' : 'console',
      picture: menuPicture ?? await desk.capture('clusters-switch', places[1]),
      reason: (opensLink ? '' : 'Connect to another leaves the link form closed. ') +
        'After both links were saved, switching both ways from the upper left restored each installation’s screen.',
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
    const [newApi, oldApi] = contracts.map(operationIds);
    const pauseAtEnd = schema => Object.hasOwn(schema.components.schemas.EphemeralSpec.properties, 'pauseAtEnd');
    if (!newApi.has('listSettings') || oldApi.has('listSettings') || !pauseAtEnd(contracts[0]) || pauseAtEnd(contracts[1])) {
      throw new TrialError('The installed API contracts did not have the selected setting and request differences');
    }
    const observed = [];
    for (const [index, revision] of ['current', 'previous'].entries()) {
      const control = controls[1 - index];
      await desk.inFreshHome(async () => {
        if (revision === 'previous') installCompatibilityPackage();
        await desk.launch();
        await connect(desk, control, { title: names[1 - index] });
        await login(desk, control);
        await desk.close();
        await desk.launch();
        let view;
        try {
          if (revision === 'current') {
            view = ui.settings;
            await visit(desk, view);
            await desk.waitFor(ui.missingSettings);
            await visit(desk, ui.projects);
            await desk.waitFor(ui.project, /button/);
          } else {
            view = ui.requestDetail;
            const request = stageRequest(desk, screenFixture(desk).project, { pauseAtEnd: true });
            if (request.spec?.pauseAtEnd !== true || request.state !== 'refused') {
              throw new TrialError('The current installation did not return the expected request and its newer field');
            }
            await desk.key(ui.previousProjectsShortcut);
            await desk.waitFor(ui.projects, /landmark/);
            await desk.click(ui.queue, /button|tab/);
            await desk.waitFor(ui.queue, /landmark/);
            await desk.press(ui.request);
            await desk.waitFor(view, /landmark/);
            await desk.waitFor(contains(request.spec.image));
            await desk.waitFor(ui.refused);
          }
          observed.push({ revision, picture: await desk.capture(`clusters-${revision}-compatibility`) });
        } catch (error) {
          const picture = await desk.capture(`clusters-${revision}-compatibility-failed`).catch(() => null);
          const reason = error instanceof ConsoleError || error instanceof TrialError ? error.message : 'Unexpected trial error';
          observed.push({ revision, picture, reason, cause: error instanceof ConsoleError ? 'console' : 'trial' });
        }
      });
    }
    const failed = observed.filter(item => item.reason);
    return {
      status: failed.length ? 'failed' : 'passed',
      cause: failed.some(item => item.cause === 'console') ? 'console' : 'trial',
      picture: (failed.length ? failed : observed).find(item => item.picture)?.picture ?? null,
      reason: failed.length ? failed.map(item => `${item.revision} Console: ${item.reason}`).join('. ')
        : 'The newer Console explained that the old installation lacks Settings and kept Projects usable. The older Console read a real request and displayed its refusal despite the extra pause-at-end field.',
    };
  });
}
