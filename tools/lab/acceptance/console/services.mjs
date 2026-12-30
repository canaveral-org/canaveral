import { cli, connect, credentials, go, OWNER, requireConsole, signIn } from './accounts.mjs';
import { setTimeout as delay } from 'node:timers/promises';
import { ConsoleError, NotRun, TrialError, until } from './desktop.mjs';
import { flat, sayNames } from './privacy.mjs';
import { openServiceTab } from './steps.mjs';

// The registry of the lab. It is outside the network of the machines.
const OUTSIDE = '192.31.196.1 5000';
// Each service writes what it finds, so that one which stopped cannot pass
// as one without access. It first reaches its own web server: a probe that
// cannot even do that says nothing about the outside. BusyBox takes all that
// follows -e as the program, so that comes last. The second address and the
// routes are only for the report of a failure.
const PROBE = address => `timeout 4 nc -w 2 ${address} -e /bin/true`;
const REACH = `/bin/sh -c "httpd -p 8099 -h /www; while :; do if ! ${PROBE('127.0.0.1 8099')}; then echo probe broken; elif ${PROBE(OUTSIDE)}; then echo outside open; else echo outside closed; fi; ${PROBE('1.1.1.1 443')} && echo internet open || echo internet closed; /bin/busybox ip route; sleep 2; done"`;
const KEEP = '/bin/sh -c "while :; do test -s /data/value || cut -c1-12 /proc/sys/kernel/random/uuid > /data/value; echo kept $(cat /data/value); sleep 2; done"';
// An app with a page that names its copy and the setting it was given, and
// another app of the project that asks for that page.
const GREETING = 'hello-from-the-form';
const ANSWER = '/bin/sh -c "mkdir -p /tmp/www; echo $GREETING from $(cut -c1-8 /proc/sys/kernel/random/uuid) > /tmp/www/index.html; echo serving $(cat /tmp/www/index.html); exec httpd -f -p 8080 -h /tmp/www"';
const ASK = '/bin/sh -c "while :; do echo answer $(timeout 4 /bin/busybox wget -q -O - http://trial-answers:8080/); sleep 1; done"';

function lab(desk) {
  const cluster = credentials();
  const scope = ['--organisation', cluster.read('org'), '--project', cluster.read('project')];
  const run = (...args) => cli(desk, '--api', cluster.read('origin'), '--ca-cert', `${process.env.CVL_REGISTRY}/ca.pem`,
    '--session-file', `${cluster.root}/session.json`, ...args);
  const service = (...args) => run('service', ...scope, ...args);
  const show = name => service('show', name);
  return {
    cluster, show, again: [],
    volumes: () => run('volume', ...scope, 'list')?.items ?? [],
    machine: () => run('node', 'list')?.items.find(node => node.cluster?.roles.host.includes('container')),
    // The copies that run now, and nothing of the ones before them.
    copies: name => {
      const shown = show(name);
      return shown?.observed?.filter(one => one.state === 'ready' && one.generation === shown.generation) ?? [];
    },
    copy(name) { return this.copies(name)[0]; },
    lines: name => {
      const text = desk.output(process.env.CVL_CLI, ['--output', 'json', '--api', cluster.read('origin'), '--ca-cert',
        `${process.env.CVL_REGISTRY}/ca.pem`, '--session-file', `${cluster.root}/session.json`,
        'service', ...scope, 'logs', name]);
      const lines = text.split('\n').filter(Boolean).map(line => JSON.parse(line));
      const run = lines.at(-1)?.run;
      return lines.filter(line => line.run === run && line.stream === 'stdout');
    },
  };
}

/** Why a copy does not run, in the words that the API gives. */
function placement(shown) {
  const steps = (shown?.replicaSteps ?? []).map(step => step.remotePlacement?.state ?? step.step ?? step.state);
  const conditions = (shown?.conditions ?? []).flatMap(one => [one.type, one.reason]);
  return [...new Set([shown?.state, ...steps, ...conditions])].filter(Boolean).join(', ').slice(0, 180);
}

async function ready(at, name, not) {
  let copy;
  try {
    copy = await until('not ready', () => {
      const one = at.copy(name);
      return one && one.permitId !== not && one;
    }, { seconds: 240, ErrorType: TrialError });
  } catch {
    throw new NotRun(`No copy of ${name} became ready: ${placement(at.show(name))}`);
  }
  return copy;
}

/** Waits for lines that a copy wrote after this moment. */
async function says(at, name, wanted, seconds = 60) {
  const since = Date.now();
  try {
    return await until('silent', () => {
      const lines = at.lines(name);
      const recent = lines.filter(line => line.atMillis > since - 1500 && wanted.test(line.text));
      return recent.length >= 2 && lines;
    }, { seconds });
  } catch (error) {
    if (!(error instanceof ConsoleError)) throw error;
    const last = sayNames(at.lines(name).slice(-12).map(line => ({ name: line.text })));
    throw new ConsoleError(`${name} did not write "${wanted.source}". It wrote last: ${last || 'nothing'}`);
  }
}

// Small, so that all of them fit on the machine of the lab together.
const SIZE = { cpu: '0.05', memory: '64 MB' };

async function create(desk, at, name, command, { internet = false, copies = 1, more = async () => {} } = {}) {
  await go(desk, 'Services');
  await desk.press('New service');
  await desk.fill('Image', process.env.CVL_IMAGE);
  await desk.press('Look up');
  await desk.waitFor('Name of the service', /entry/);
  await desk.fill('Name of the service', name);
  await desk.press(/^Command: /);
  await desk.fill(/^Program name or path/, command);
  await desk.press(/^Internet access: /);
  // The form keeps what an earlier step left in it.
  const box = await desk.waitFor('Let it open connections to the internet', /check box/);
  if (box.checked !== internet) {
    await desk.focus(box.name, /check box/);
    await desk.key('space');
  }
  await desk.waitFor(internet ? 'Internet access: On' : /^Internet access: Off/);
  await desk.press(/^Size: /);
  for (let copy = 1; copy < copies; copy++) await desk.press('One copy more');
  await desk.press(/^Another size\b/);
  await desk.fill('CPUs', SIZE.cpu);
  await desk.fill('Memory', SIZE.memory);
  await desk.waitFor(new RegExp(`^Size: ${copies} cop(y|ies), ${SIZE.cpu} CPU, ${SIZE.memory}`));
  await more();
  await desk.press('Create service');
  const made = await until('The Console did not create the service', () => {
    try { return at.show(name); } catch { return null; }
  });
  requireConsole((made.spec.workload.config.internetAccess === true) === internet,
    'The service has another choice for internet access than the form showed');
  const { resources } = made.spec.workload.config.containers[0];
  requireConsole(resources.cpuMillicores === 50 && [64e6, 64 * 2 ** 20].includes(resources.memoryBytes),
    'The service has another size than the form showed');
  return made;
}

async function openService(desk, name) {
  await go(desk, `${name}, Trial Project`, name);
  await desk.waitFor(name);
}

async function settings(desk, name) {
  await openService(desk, name);
  await openServiceTab(desk, 'Settings');
  await desk.waitFor('Change', /button/);
}

async function switchInternet(desk, at, name, on) {
  const before = at.copy(name)?.permitId;
  await settings(desk, name);
  await desk.press('Change');
  await desk.press(/^Internet access\. /);
  await desk.waitFor(on ? 'Turn on internet access' : 'Turn off internet access');
  // A report of the machine can come between. The Console then asks to try
  // again, and a person does.
  let presses = 0;
  await until('The API did not get the change of internet access', async () => {
    if (!presses || (presses < 4 && await desk.has(/^The service changed just before this arrived/))) {
      presses++;
      await desk.press(on ? 'Turn on' : 'Turn off');
      await delay(1000);
    }
    return (at.show(name)?.spec.workload.config.internetAccess === true) === on;
  });
  if (presses > 1) at.again.push(`${on ? 'on' : 'off'} ${presses} times`);
  return ready(at, name, before);
}

async function internet(desk, at) {
  const name = 'trial-reach';
  await create(desk, at, name, REACH, { internet: true });
  await ready(at, name);
  await says(at, name, /^outside open$/);

  await switchInternet(desk, at, name, false);
  const closed = await says(at, name, /^outside closed$/);
  requireConsole(!closed.some(line => line.text === 'outside open'),
    'A service without internet access still reached an address outside');
  requireConsole(at.copy(name), 'The service without internet access did not keep running');

  await switchInternet(desk, at, name, true);
  await says(at, name, /^outside open$/);
  return {
    status: 'passed',
    reason: 'Made with internet access in the Console: it reached an outside address. Turned off: the running copy wrote that it is closed. Turned on again: open.'
      + (at.again.length ? ` The Console asked to press again: ${at.again.join(', ')}.` : ''),
    picture: await desk.capture('services-internet', name),
  };
}

async function volume(desk, at) {
  const name = 'trial-files';
  const machine = at.machine();
  if (!machine) throw new TrialError('The lab has no machine for containers');
  await create(desk, at, name, KEEP);
  const first = await ready(at, name);

  await settings(desk, name);
  await desk.press('New volume');
  await desk.waitFor(new RegExp(machine.name));
  await desk.fill(/^Name, such as uploads/, 'notes');
  await desk.fill('Size in GB', '1');
  // It asks for a machine only when it does not know yet where the app runs.
  if ((await desk.nodes()).some(node => node.role === 'radio button' && node.name === machine.name)) {
    at.again.push('machine');
    await desk.focus(machine.name, /radio button/);
    await desk.key('space');
  }
  await desk.press('Make');
  await desk.waitFor('Give a volume to the service');
  const made = await until('The machine did not make the volume', () =>
    at.volumes().find(one => one.spec.name === 'notes' && (one.observed ?? one.state)), { seconds: 90 });
  requireConsole(JSON.stringify(made.spec).includes(machine.id), 'The volume is not on the machine that the Console named');
  await desk.fill(/^Folder in the app/, '/data');
  // The dialog refuses until the machine has made the volume, and says so.
  await until('The Console did not give the volume to the service', async () => {
    if (await desk.has('Give a volume to the service')) await desk.press('Give');
    return at.show(name)?.spec.workload.config.containers[0].volumes.length === 1;
  }, { seconds: 90 });
  const second = await ready(at, name, first.permitId);
  const kept = (await says(at, name, /^kept \S+$/)).at(-1).text;

  await settings(desk, name);
  await desk.press('Restart');
  await desk.waitFor('Restart service');
  await desk.press('Restart');
  await ready(at, name, second.permitId);
  const after = (await says(at, name, /^kept \S+$/)).at(-1).text;
  requireConsole(after === kept, 'The service did not find its file after a restart');
  return { kept, asked: at.again.includes('machine') };
}

/** A service with everything that the form offers, and an app that uses it. */
async function answers(desk, at) {
  const name = 'trial-answers';
  const made = await create(desk, at, name, ANSWER, {
    copies: 2,
    more: async () => {
      await desk.press(/^Ports: /);
      await desk.fill('Port', '8080');
      await desk.fill('Name, if you want one', 'web');
      await desk.press('Add port');
      await desk.waitFor('Ports: web 8080');
      const check = await desk.waitFor('Send traffic only while the first port answers', /check box/);
      requireConsole(check.checked, 'The form does not offer a health check for the port');
      await desk.press(/^Environment variables: /);
      await desk.press('Add variable');
      await desk.fill('Name', 'GREETING');
      await desk.fill('Value', GREETING);
      await desk.waitFor('Environment variables: 1 variable');
    },
  });
  const { replicas, containers: [container] } = made.spec.workload.config;
  requireConsole(replicas === 2, 'The service has another number of copies than the form showed');
  requireConsole(container.ports.length === 1 && container.ports[0].name === 'web' && container.healthCheck?.port === 'web',
    'The service has another port or health check than the form showed');
  requireConsole(container.environment?.some(one => one.name === 'GREETING' && one.value === GREETING),
    'The service did not get the setting of the form');
  try {
    await until('not ready', () => at.copies(name).length === 2, { seconds: 240, ErrorType: TrialError });
  } catch {
    throw new NotRun(`The two copies of ${name} did not become ready: ${placement(at.show(name))}`);
  }

  await create(desk, at, 'trial-asks', ASK);
  await ready(at, 'trial-asks');
  const page = new RegExp(`^answer ${GREETING} from ([0-9a-f]{8})$`);
  await until('The other app did not get an answer from both copies', () =>
    new Set(at.lines('trial-asks').map(line => page.exec(line.text)?.[1]).filter(Boolean)).size === 2, { seconds: 90 });

  await openService(desk, name);
  await desk.waitFor(/\b2 (?:of 2 )?copies\b/);
  return {
    status: 'passed',
    reason: 'Made in the Console with a setting, a port, its health check and two copies. Both became ready on the machine, and another app of the project got the page with the setting from each of them.',
    picture: await desk.capture('services-answers', name),
  };
}

/** What each of the five tabs says about a service that runs. */
async function tabs(desk) {
  const name = 'trial-answers';
  await openService(desk, name);
  const says = {
    Deployments: /^Active$/, Variables: /GREETING/, Metrics: /^Processor: /, Logs: /serving hello-from-the-form/, Settings: /^Go to a setting$/,
  };
  for (const [tab, wanted] of Object.entries(says)) {
    await openServiceTab(desk, tab);
    await until(`The ${tab} tab does not say how the running service does`, async () => {
      const panel = (await desk.nodes()).find(node => node.name === tab && node.role !== 'page tab' && flat(node).some(one => wanted.test(one.name)));
      return Boolean(panel);
    });
  }
}

async function seen(desk, at) {
  const [one] = at.volumes().filter(item => item.spec.name === 'notes');
  requireConsole(one, 'The API does not list the volume that the Console made');
  await go(desk, 'Databases');
  await desk.waitFor(/^notes, volume of 1 GB, .*used by trial-files/);
}

export async function services(desk, check) {
  const at = lab(desk);
  await connect(desk, at.cluster);
  await signIn(desk, at.cluster.read('account'), at.cluster.read('password'), OWNER);
  // A window that had a secret in it is never photographed.
  await desk.close();
  await desk.launch();

  await check('266-1', () => internet(desk, at));
  await desk.key('Escape');
  let volumes;
  await check('267-1', async () => {
    volumes = await volume(desk, at);
    return {
      status: 'passed',
      reason: 'A service made in the Console wrote a file on its volume and found it after a restart from the Console. A new version and a restart of the machine are proven by the installed Linux trial.'
        + (volumes.asked ? ' The Console asked for the machine although the app ran on it.' : ''),
      picture: await desk.capture('services-volume', 'trial-files'),
    };
  });
  await desk.key('Escape');
  await check('267-6', async () => {
    if (!volumes) throw new NotRun('No service with a volume ran in this trial');
    await seen(desk, at);
    return {
      status: 'passed', reason: 'Made with its machine named, given to a service and listed in the Console. The CLI lists the same volume.',
      picture: await desk.capture('services-volumes-list', 'notes'),
    };
  });
  await desk.key('Escape');
  await check('297-1', () => answers(desk, at));
  await desk.key('Escape');
  await check('306-6', async () => {
    if (at.copies('trial-answers').length !== 2) throw new NotRun('No service with a port ran in this trial');
    await tabs(desk);
    return {
      status: 'not run',
      reason: 'The five tabs show a running service. That the panel leaves its block in view is graded by the canvas group.',
      picture: await desk.capture('services-tabs', 'trial-answers'),
    };
  });
}
